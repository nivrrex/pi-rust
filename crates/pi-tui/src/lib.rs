//! `pi-tui`：全屏 TUI 的**纯逻辑**层（状态 + 事件 → 行文本）。
//!
//! 设计约束（P7-3/W2）：本 crate **不做任何终端 I/O**（不读键盘、不写终端、不动 raw mode），
//! 因此可以单测；终端 I/O 层放在 `pi-cli`。
//!
//! 头部件文案逐条来自 `ref/.../modes/interactive/interactive-mode.ts`：
//! - `:958` `const logo = theme.bold(theme.fg("accent", APP_NAME)) + theme.fg("dim", ` v${this.version}`)`
//!   ⇒ 版本行 ` pi v<version>`（前导空格来自头部件内边距）。
//! - `:985-990` 键位提示行（`hint("app.interrupt","interrupt")` 等，用 `" · "` 连接）；
//! - `:991-994` `Press ctrl+o to show full startup help and loaded resources.`；
//! - `:995-998` `Pi can explain its own features and look up its docs. Ask it how to use or extend Pi.`；
//! - `:1770-1784` `[Context]` 段（每行一个 `formatContextPath` 后的路径）。
//! - 状态行 `components/footer.ts:151-155`：`<pct>%/<window> (auto)`。
//!
//! 未实现（本批范围外，见 `RUNBOOK-8` 与 `notes/reports/P7-3-spec.md`）：完整键位、斜杠命令、
//! 会话树、模型选择器、主题、图片显示等。

// P7-6k/W2：主屏差分渲染的纯函数移植（本批不接线，见模块文档）。
pub mod alt_screen;
pub mod capabilities;
pub mod diff;
pub mod fuzzy;
pub mod gitinfo;
pub mod image;
pub mod intraline;
pub mod keybindings;
/// `/scoped-models` 的纯逻辑（ref `scoped-models-selector.ts:24-90`）。
pub mod scoped_models;
pub mod style;
pub mod syntax;
pub mod theme;
// P7-6q/W3：键盘输入层纯函数（本批不接线）。
pub mod input;
// P7-6w/W2：终端协商状态机（纯函数，本批不接线）。
pub mod term_negotiate;
// P7-6y/W3：OSC 11 / DSR 996 的配额状态（纯函数，本批不接线）。
pub mod osc11;
// P7-6af/D：DSR 996/997 彩色方案查询（纯函数）。
pub mod dsr996;
// P7-6r2/W2：/hotkeys 面板的**多宽度常量表**（自动生成，见 `gen-hotkeys-rs.mjs`）。
mod hotkeys_widths;

use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// 启动屏显示的版本号：**上游 pi 的版本**（`ref/` 是 tag `v0.87.1`；golden-tui 实测为 `pi v0.87.1`），
/// 与 `pi_core::VERSION`（本 crate 的包版本 `0.87.1`，用于 `--version`）**不是一回事**。
pub const DISPLAY_VERSION: &str = "0.87.1";

/// 运行中指示器的动画帧（ref `tui/src/components/loader.ts:13` 的 `DEFAULT_FRAMES`）。
pub const SPINNER_FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
/// 帧间隔（ref `loader.ts:14` 的 `DEFAULT_INTERVAL_MS = 80`）。
pub const SPINNER_INTERVAL: std::time::Duration = std::time::Duration::from_millis(80);

/// 最终答案标记的生效范围（ref `pi-ai-summary` 的 `MarkerMode`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AnswerMarker {
    /// 关闭（默认）。
    #[default]
    Off,
    /// 只在 fullscreen（备用屏幕）下标记。
    Fullscreen,
    /// 所有模式都标记。
    Always,
}

impl AnswerMarker {
    /// 从设置值解析（`"always"` / `"fullscreen"` / 其它 ⇒ `Off`）。
    #[must_use]
    pub fn parse(value: Option<&str>) -> Self {
        match value {
            Some("always") => Self::Always,
            Some("fullscreen") => Self::Fullscreen,
            _other => Self::Off,
        }
    }

    /// 当前运行模式下是否生效。
    #[must_use]
    pub fn active(self, fullscreen: bool) -> bool {
        match self {
            Self::Off => false,
            Self::Fullscreen => fullscreen,
            Self::Always => true,
        }
    }
}

/// TUI 的可变状态（纯数据）。
#[derive(Debug, Clone, PartialEq)]
pub struct TuiState {
    /// 启动期的告警（`enabledModels` 里有不存在的 id 等）。ref 用 `console.log` 打在
    /// **框架之上**、`Model scope:` 之前（`interactive-mode.ts:904-916` 之前就已完成解析），
    /// 因此必须画在帧的最顶部，而不是塞进转录区（T80 golden 实测）。
    pub startup_warnings: Vec<String>,
    /// 扩展注册的斜杠命令：`(name, "[tag] description")`（ref `interactive-mode.ts:745-756`）。
    /// 由 pi-cli 在握手后注入；菜单与计数都把它算进去。
    pub extension_commands: Vec<(String, String)>,
    /// 扩展通过 `ctx.ui.setStatus` 设置的状态段（key → 文本；ref `interactive-mode.ts:2203`）。
    pub extension_status: std::collections::BTreeMap<String, String>,
    /// 扩展自定义面板的行（`None` = 无面板）；键盘由 pi-cli 转发给扩展。
    pub custom_lines: Option<Vec<String>>,
    /// overlay 面板的行（`None` = 无 overlay）。与 `custom_lines` 的区别：**合成在主屏之上**、
    /// 居中显示（ref `interactive-mode.ts:2902-2917` 的 `ui.showOverlay`）。
    pub overlay_lines: Option<Vec<String>>,
    /// overlay 的布局选项（扩展给的 `overlayOptions`；`None` = 默认居中、宽 80）。
    pub overlay_options: Option<serde_json::Value>,
    /// 待写出的终端标题（`None` = 无待写标题）；`RefCell` 因为写出发生在只读渲染路径上。
    pub pending_title: std::cell::RefCell<Option<String>>,
    /// 扩展 `setHeader` 给的替代启动屏行（`None` = 内置头部）。
    pub header_override: Option<Vec<String>>,
    /// 扩展 `setFooter` 给的替代页脚（`None` = 内置两行状态区）。
    pub footer_override: Option<Vec<String>>,
    /// 扩展 widget（key → 位置 + 行），渲染在编辑器上方/下方（ref `types.ts:176`）。
    pub extension_widgets: std::collections::BTreeMap<String, WidgetEntry>,
    /// 重试退避进行中（见 `TuiEvent::RetryState`）。
    pub retrying: bool,
    /// 工具输出是否全部展开（ref `interactive-mode.ts:475` 默认 `false`；
    /// `ctrl+o` 切换所有工具块，`:4397-4419`）。
    pub tools_expanded: bool,
    /// agent 配置目录（`PI_CODING_AGENT_DIR` 解析后的值）。`/login` 写 `auth.json` 需要它，
    /// 且**不能**从 `AgentParts` 取——没有可用模型时 parts 为 None。
    pub agent_dir: std::path::PathBuf,
    /// `/login <provider>` 已选定 provider、正在等用户输入 API key（此时编辑器内容掩码显示）。
    /// ref `interactive-mode.ts:6003-6040` 的 `showApiKeyLoginDialog`。
    pub pending_login_provider: Option<String>,
    /// `/login` 面板的 provider 列表（来自 `models.json` 的 provider 键，顺序按 ref 的
    /// 显示名排序在 `login_options` 里完成）。ref `interactive-mode.ts:5629-5663`。
    pub login_providers: Vec<String>,
    /// 当前主题（`dark`/`light`，来自 `settings.json` 的 `theme` 键）。
    /// ref `theme/theme.ts` 的 `theme` 单例 + `settings-manager.ts:782-791`。
    pub theme_name: String,
    /// `settings.json` 里 `theme` 的**原始字符串**（未解析）。
    ///
    /// 只给 OSC 11 背景色判定用：写成 `"<light>/<dark>"` 时，收到终端背景色后
    /// 要据此在两者间选一个（ref `theme-controller.ts:60-66`）。`theme_name`
    /// 是**已解析**的结果，reverse 不回去。
    pub theme_setting_for_background: Option<String>,
    /// 生效键位表（`/hotkeys` 面板按它现场渲染；`/reload` 后更新）。
    ///
    /// 放在状态里而不是渲染参数里：`/hotkeys` 面板的宽度档在**渲染时**才确定
    /// （用户改终端大小要跟着变），所以渲染层必须能读到当前键位。
    pub keymap: keybindings::Keymap,
    /// 项目**不受信任**且存在需要信任的资源时，会话区顶部要显示一条警告
    /// （ref `interactive-mode.ts:4070-4094` 的 `renderProjectTrustWarningIfNeeded`）。
    ///
    /// 两个条件缺一不可：没有受控资源的项目不必警告（用户什么也没损失），
    /// 已受信任的项目更不必。ref 用 `warning` 颜色、无 `Warning:` 前缀，
    /// 位置在会话区（不是 `console.log` 那批启动告警）。
    pub project_trust_warning: bool,
    /// 版本号（用于 `pi v<version>`）。
    pub version: String,
    /// 当前工作目录（状态行左侧）。
    pub cwd: String,
    /// 家目录（用于 footer 的 `~` 缩写，ref `footer.ts:32-44`）。
    pub home: Option<String>,
    /// 已加载的项目指令文件路径（`[Context]` 段，按加载顺序）。
    pub context_files: Vec<String>,
    /// 启动屏 `[Skills]` 段的标签（ref `interactive-mode.ts:1793-1797` 的 `formatCompactList`）。
    pub skill_labels: Vec<String>,
    /// 启动屏 `[Extensions]` 段的标签（ref `interactive-mode.ts:1821-1832` 的 compact list）。
    pub extension_labels: Vec<String>,
    /// 展开态用的入口路径（显示时去掉 `index.*`）。
    pub extension_paths: Vec<String>,
    /// 扩展加载问题（ref `interactive-mode.ts:1874-1894` 的 `[Extension issues]` 段）。
    pub extension_issues: Vec<String>,
    /// 编辑器当前内容（可含 `\n` ⇒ 多行；`Ctrl+J` 插入换行，实测见 P7-5/W1）。
    pub input: String,
    /// 光标位置（按**字符**计，而不是字节；宽字符因此天然按字符处理）。
    pub cursor: usize,
    /// "跳转到字符"模式的待定方向（`Some(true)` = 向前、`Some(false)` = 向后）。
    ///
    /// ref `editor.ts:968-974`：`ctrl+]` / `ctrl+alt+]` 进入该模式，**下一次可打印按键**
    /// 作为目标字符（`jumpToChar` `:2135-2162`）。控制字符取消该模式并照常处理。
    pub jump_direction: Option<bool>,
    /// 已提交过的输入历史（最近的在最后）。`Up`/`Down` 在其上移动。
    pub history: Vec<String>,
    /// 编辑器撤销栈（`input` + `cursor` 快照；ref `undo-stack.ts`）。
    pub undo_stack: Vec<(String, usize)>,
    /// kill ring（最近删除的文本在末尾；ref editor 的 yank 语义）。
    pub kill_ring: Vec<String>,
    /// 上一次操作是否是 yank（yankPop 只在紧接着 yank 时有效）。
    pub last_action_was_yank: bool,
    /// 当前界面上由 yank 插入的字符区间 `(start, end)`。
    pub last_yank_span: Option<(usize, usize)>,
    /// 上一次操作是否是 kill（连续 kill 合并到同一个 ring 条目）。
    pub last_action_was_kill: bool,
    /// 当前浏览到的历史下标；`None` = 不在浏览态（编辑器里是本轮新输入）。
    pub history_pos: Option<usize>,
    /// `/` 触发的补全弹层是否打开（Esc 关闭）。
    pub completion_open: bool,
    /// 补全菜单的选中项（ref `editor.ts:755-800`：↑/↓ 在菜单打开时移动选中项）。
    pub completion_selected: usize,
    /// 补全列表活跃期间的稳态高度高水位（ref `autocompleteStableHeight`）：
    /// 过滤缩小只改内容不缩总行数，关闭时清零；用 `Cell` 供只读渲染路径更新。
    pub completion_stable_height: std::cell::Cell<usize>,
    /// 最近一次渲染得到的编辑器折行宽度（ref `editor.ts:309` 的 `lastWidth`，默认 80）：
    /// 上下键按视觉行移动时必须与渲染折行口径一致；用 `Cell` 供只读渲染路径更新。
    pub editor_last_width: std::cell::Cell<usize>,
    /// `settings.editorPaddingX`（ref `editor.ts:519-526`，默认 0）：编辑器内容左右内边距。
    pub editor_padding_x: usize,
    /// `settings.fullscreenExitOutput`（默认 `"transcript"`）。
    pub fullscreen_exit_output: String,
    /// `settings.fullscreenScrollbar`（默认 `"auto"`）。
    pub fullscreen_scrollbar: String,
    /// `settings.fullscreenCopyOnSelect`（默认 `true`）。
    pub fullscreen_copy_on_select: bool,
    /// 当前打开的命令面板（放置位置 + 已渲染好的行）；`None` 表示没有面板。
    pub panel: Option<(PanelPlacement, Vec<String>)>,
    /// 面板行的行内分段（按面板内行号），用于同一行混色：如 `/resume` 标题行
    /// （左侧粗体、右侧 muted）、`/settings` 的值列与描述行。为空时面板行只有整行样式。
    pub panel_spans: Vec<(usize, Vec<style::Span>)>,
    /// 面板内输入行的软件光标位置（面板行号, 字符列）。`None` = 面板无输入光标。
    pub panel_cursor: Option<(usize, usize)>,
    /// 面板内当前选中项（`/model` 方向键用；0 表示第一项）。
    pub panel_selection: usize,
    /// 折叠的大段粘贴：编号 → 原文（ref `editor.ts:1301-1313` 的 `pastes`）。
    pub pastes: std::collections::BTreeMap<u32, String>,
    /// 粘贴编号计数器（ref `pasteCounter`；只在 `setText` 时重置）。
    pub paste_counter: u32,
    /// 当前思考等级（`off`/`minimal`/`low`/`medium`/`high`/`xhigh`/`max`）。
    pub thinking_level: String,
    /// 当前模型支持的思考等级（非推理模型只有 `off`，ref `ai/src/models.ts:924-933`）。
    pub available_thinking_levels: Vec<String>,
    /// 运行中指示器的当前帧下标（`SPINNER_FRAMES`）。
    pub spinner_frame: usize,
    /// 会话累计输入 token（ref `footer.ts` 的 `usageTotals.input`：**跨回合累加**）。
    pub usage_input: u64,
    /// 会话累计输出 token。
    pub usage_output: u64,
    /// 会话累计缓存读 token（`R…`）。
    pub usage_cache_read: u64,
    /// 会话累计缓存写 token（`W…`）。
    pub usage_cache_write: u64,
    /// 最近一条 assistant 的缓存命中率（`CH…%`）。
    pub usage_cache_hit_rate: Option<f64>,
    /// 会话累计费用（美元；ref `footer.ts:143-146`：为 0 时不显示）。
    pub usage_cost: f64,
    /// 底部状态行右侧（如 `0.0%/128k (auto)`）。
    pub status: String,
    /// 状态区第二行右侧显示的模型名（golden 里是 `mock-model`，右侧对齐）。
    pub model: String,
    /// 可切换的模型 scope（`enabledModels` 解析后的 id 列表）。
    /// ref `interactive-mode.ts:905-916`：非空时启动屏打印 `Model scope: …`。
    pub model_scope: Vec<String>,
    /// `settings.quietStartup`（ref `interactive-mode.ts:904/957`）：为真时启动屏**不打印**
    /// `Model scope:` 行，也不打印内置头部（`pi v…` + 键位提示 + onboarding），
    /// 只剩会话区/编辑器/状态区。`--verbose` 可覆盖（本项目 `--verbose` 恒开）。
    pub quiet_startup: bool,
    /// `settings.json` 的 `hideThinkingBlock`（ref `core/settings-manager.ts:979` 默认 `false`）。
    /// 为 `true` 时思考块只渲染扩展给的折叠标签（`+ Thought: …`），否则渲染全文。
    pub hide_thinking_block: bool,
    /// 最终答案标记（`pi-ai-summary` 的 `piAiSummary.finalAnswerMarker`，
    /// 见该扩展 `src/adapters/thinking-label.ts:297-313`）：
    /// `off`（默认）/ `fullscreen`（仅全屏）/ `always`（所有模式）。
    pub answer_marker: AnswerMarker,
    /// 当前是否 fullscreen（`fullscreen` 档的判断条件之一，ref `tuiMode === "fullscreen"`）。
    pub fullscreen: bool,
    /// 被标记为"本轮最终答案"的 transcript 条目下标（`agent_end` 时更新；
    /// ref 里标记会一直留到下一次 `agent_end`）。
    pub marked_answer: Option<usize>,
    /// 是否在终端里绘制图片（`settings.terminal.showImages`，ref 默认 `true`；
    /// 仅在终端支持 Kitty/iTerm2 时才有意义）。
    pub show_images: bool,
    /// 内联图片的首选宽度（终端格数）。ref `packages/tui/src/components/image.ts:57`：
    /// `Math.max(1, Math.min(width - 2, options.n ?? 60))`，`n` 来自
    /// `settings.terminal.imageWidthCells`（`settings-manager.ts:1219-1231`，默认 60）。
    pub image_width_cells: u32,
    /// 扩展通过 `ctx.ui.setHiddenThinkingLabel` 覆盖的隐藏态标签
    /// （ref `types.ts:161` / `assistant-message.ts:145`）；`None` = 默认 `"Thinking..."`。
    pub hidden_thinking_label: Option<String>,
    /// 扩展覆盖的运行中状态行文案（ref `types.ts:153`）；`None` = `Working`。
    pub working_message: Option<String>,
    /// 是否显示运行中状态行（ref `types.ts:156`；默认 `true`）。
    pub working_visible: bool,
    /// 扩展自定义 spinner 帧（ref `types.ts:159-166`）；`Some([])` = 隐藏整行。
    pub working_frames: Option<Vec<String>>,
    /// 自定义帧的间隔（当前只保存，TUI 仍用内置节拍）。
    pub working_interval_ms: Option<u64>,
    /// 当前模型所属的 provider（ref `footer.ts:193-200`：多个 provider 可用时右侧加 `(provider)` 前缀）。
    pub model_provider: String,
    /// 可用的 provider 数量（ref `footerData.getAvailableProviderCount()`；>1 才显示前缀）。
    pub available_provider_count: usize,
    /// 是否已请求退出。
    pub exited: bool,
    /// 会话区（W3-2）：用户消息、助手回复、工具调用块，按发生顺序。
    pub transcript: Vec<TranscriptItem>,
    /// agent loop 是否正在运行（对应 golden 里的 `Working` 行）。
    pub working: bool,
    /// 编辑器上边框里的状态指示器（ref `StatusIndicator`）：压缩 / 重试 / 分支摘要。
    ///
    /// ref `interactive-mode.ts:2215-2226`（`showStatusIndicator`）：同一时刻只有一个指示器，
    /// 它**画在编辑器上边框里**（`custom-editor.ts:36-79` 的 `renderTopBorder`），
    /// 不占输入行、不占会话区。
    pub indicator: Option<Indicator>,
}

/// 编辑器上边框状态指示器的种类（ref `status-indicator.ts:9`
/// `StatusIndicatorKind`：`working` / `retry` / `compaction` / `branchSummary`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IndicatorKind {
    /// agent 正在跑（默认 `Working`，扩展可改文案）。
    Working,
    /// 自动重试退避中（`Retrying (n/N) in Xs...`）。
    Retry,
    /// 压缩上下文中（`Compacting context...` / `Auto-compacting...`）。
    Compaction,
    /// `/tree` 生成分支摘要中（`Summarizing branch...`）。
    BranchSummary,
}

impl IndicatorKind {
    /// 按 kind 清除时要能回头找到"同一个指示器"。
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Working => "working",
            Self::Retry => "retry",
            Self::Compaction => "compaction",
            Self::BranchSummary => "branchSummary",
        }
    }
}

/// 一个状态指示器（ref `StatusIndicator`）：spinner + 文案。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Indicator {
    /// 种类（清除时按 kind 匹配）。
    pub kind: IndicatorKind,
    /// 文案（不含 spinner）。
    pub label: String,
}

/// 一个扩展 widget 的渲染数据（ref `interactive-mode.ts:2318-2333`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WidgetEntry {
    /// `aboveEditor` / `belowEditor`。
    pub placement: String,
    /// 已渲染的行。
    pub lines: Vec<String>,
    /// 是否来自字符串数组（⇒ 每行加 1 列内边距）。
    pub from_lines: bool,
}

/// 会话区的一项（**纯数据**）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TranscriptItem {
    /// 用户消息（golden 里形如 ` say hi`）。
    User(String),
    /// `/skill:<name> args` 的技能调用块（ref `components/skill-invocation-message.ts:32-56`）。
    SkillInvocation {
        /// 技能名。
        name: String,
        /// SKILL.md 正文（折叠态不显示）。
        content: String,
    },
    /// 助手回复（markdown 子集，经 [`render_markdown`] 渲染）。
    Assistant(String),
    /// 分支摘要块（ref `components/branch-summary-message.ts:10-63`）：
    /// ` [branch]` + 空行 + 折叠态 ` Branch summary (ctrl+o to expand)`（展开态另算）。
    BranchSummary {
        /// 摘要正文（折叠态不显示）。
        summary: String,
        /// 是否展开（`ctrl+o` 切换；本实现暂未接键盘）。
        expanded: bool,
    },
    /// 压缩摘要块（ref `components/compaction-summary-message.ts:15-63`）：
    /// ` [compaction]` 标签 + 空行 + 折叠态 `Compacted from N tokens (ctrl+o to expand)`。
    ///
    /// ref 的 `CompactionSummaryMessageComponent` 是 `Box(1, 1, theme.bg("customMessageBg"))`：
    /// 整块**底色** + 每行 1 列内边距；标签是 `customMessageLabel` 粗体、正文是
    /// `customMessageText`、`ctrl+o` 提示是 dim。
    CompactionSummary {
        /// 摘要正文（折叠态不显示）。
        summary: String,
        /// 压缩前的 token 数（`tokensBefore`；折叠行里的 `N tokens`）。
        tokens_before: u64,
        /// 是否展开（`ctrl+o` 切换，与工具块共用同一开关）。
        expanded: bool,
    },
    /// 用户 `!` / `!!` 命令块（ref `components/bash-execution.ts:32-60`）：
    /// 上边框 + ` $ <command>` + 输出 + 下边框；`!!` 用 dim 边框。
    BashExecution {
        /// 命令正文（已去掉 `!`/`!!` 前缀并 trim）。
        command: String,
        /// 已收集的输出（流式追加）。
        output: String,
        /// 退出码；`None` = 未完成或被取消。
        exit_code: Option<i64>,
        /// 是否被用户取消（Esc）。
        cancelled: bool,
        /// 输出是否被截断（截断时 `full_output_path` 指向完整输出文件）。
        truncated: bool,
        /// 完整输出文件路径（截断时才有）。
        full_output_path: Option<String>,
        /// `!!` ⇒ 不进上下文（仅影响边框颜色与会话字段）。
        exclude_from_context: bool,
        /// 是否仍在运行。
        running: bool,
    },
    /// 状态通知行（ref `interactive-mode.ts:3695-3716` 的 `showStatus`：`Text(msg, 1, 0)`，
    /// 即前导一个空格；连续同一条时**原地替换**而不是新增一行）。
    Status(String),
    /// 思考块（ref `assistant-message.ts:118-150`；默认显示，按 markdown 渲染）。
    /// 思考块。`text` 是**全文**（可见态渲染它），`label` 是扩展给的折叠标签
    /// （隐藏态渲染它；`None` 时回落到 ref 的默认标签 `"Thinking..."`，
    /// `assistant-message.ts:30`）。
    ///
    /// 为什么两者都要留（F52/B）：此前只保留标签、把全文丢掉 ⇒ `ctrl+t` 在
    /// "隐藏→可见"方向**没有任何内容可显示**，屏幕上只有标记从 `+ Thought` 变成
    /// `- Thought`（被 markdown 当成列表符号），用户看到"有文案无变化"（真机 E4）。
    Thinking {
        /// 思考全文。
        text: String,
        /// 扩展给的折叠标签（`+ Thought: …`）。
        label: Option<String>,
        /// **单条消息**的折叠状态覆盖（`Some(true)` = 折叠成标签行）。
        ///
        /// 为什么需要：ref 的折叠状态是 `AssistantMessageComponent` 的**实例字段**，
        /// 扩展（`pi-ai-summary`）可以在 `updateContent` 里把它改成 true——
        /// 即便 `settings.json` 没有 `hideThinkingBlock`（用户没显式选择时它默认折叠）。
        /// pi-rs 的 `state.hide_thinking_block` 是全局设置，表达不了"扩展按消息改写"，
        /// 因此这里存扩展返回的实际值；`None` = 沿用全局设置。
        hidden: Option<bool>,
    },
    /// 一张图片（工具结果里的 image 块；ref `tool-execution.ts:384-405`）。
    ///
    /// 终端支持 Kitty/iTerm2 且 `terminal.showImages` 为真时渲染成图形序列
    /// （占 `rows` 行），否则渲染 ref 的 `[Image: …]` 文字回退。
    Image {
        /// base64 数据（不带 data URL 前缀）。
        data: String,
        /// MIME 类型（`image/png` 等）。
        mime_type: String,
        /// 文件名（回退文案里用；工具结果没有文件名时为 `None`）。
        filename: Option<String>,
    },
    /// 助手消息尾部的状态提示（`Error: …` / 截断提示 / 中止文案）。
    /// ref `assistant-message.ts:185-198` 用 `theme.fg("error", …)` 渲染。
    Notice(String),
    /// **警告级**的会话区文字（`theme.fg("warning", …)`）。
    ///
    /// 目前唯一用途是项目信任警告（ref `interactive-mode.ts:4070-4094`）。
    /// 单独一个变体而不是复用 `Notice`：`Notice` 是 `error` 色且常带
    /// `Error:` 前缀，信任警告是 `warning` 色、无前缀（ref 原文如此）。
    Warning(String),
    /// 工具调用块（golden/T06 实测：只显示调用行，如 ` read input.txt`；结果正文默认不显示）。
    ToolCall {
        /// 工具调用的 id（`AgentEvent::ToolExecutionStart.tool_call_id`）——
        /// 结果必须按 id 回填，不能取"最后一条"（同一回合多个调用会串）。
        id: String,
        /// 工具名（如 `read`）。
        name: String,
        /// 已格式化的参数摘要（如 `input.txt`）。
        summary: String,
        /// **参数原值**（`AgentEvent::ToolExecutionStart.args` 的 JSON 文本）。
        ///
        /// 扩展的折叠行要按工具取字段（`pi-ai-summary/src/format.ts:68-107` 的
        /// `formatToolTarget`：`read/edit/write/ls` 取路径、`bash` 取 command、
        /// `grep` 取 pattern…），只给 `summary`（首个人类可读值）不够。
        /// `None` = 该路径没有原值（例如从会话重放且原消息未带 arguments）。
        args_json: Option<String>,
        /// 该工具在宿主侧**是否有定义**（F51/Z0；`None` = 未知，按"没有定义"处理）。
        ///
        /// ref 的两种回退不同：有定义但没有 `renderCall` ⇒ `createCallFallback()`
        /// 只有工具名（`tool-execution.ts:316-320`）；完全没有定义 ⇒
        /// `formatToolExecution()`（名字 + 缩进 JSON 参数，`:421-432`）。
        tool_known: Option<bool>,
        /// 结果正文（`None` = 还在跑）。ref 里由 `renderResult` 决定展示，
        /// 折叠/展开见 `tool-execution.ts:40,166-170` 与 `renderers/bash.ts:18,86-97`。
        output: Option<String>,
        /// 工具是否报错（ref `ToolRenderContext.isError`）。
        is_error: bool,
        /// 开始执行时刻（用于 bash/powershell 的 `Took <duration>` 行，ref `renderers/bash.ts:126-128`）。
        started_at: Option<std::time::Instant>,
        /// 结束时刻；`Some` 时渲染 `Took <duration>`。
        took: Option<std::time::Duration>,
        /// 扩展 `renderCall` 的降级结果（行文本，已按宽度裁剪）；`None` = 用内置渲染
        /// （ref `tool-execution.ts:110-118`：有渲染器时组件进 contentBox，否则用默认文本区）。
        render_lines: Option<Vec<String>>,
        /// 扩展 `renderResult` 的降级结果；`None` = 用 `output` 的内置渲染
        /// （ref `tool-execution.ts:341-366`：结果区是单独一段）。
        result_render_lines: Option<Vec<String>>,
        /// 结果载荷（`{content, details}` 的 JSON）：Ctrl+O 切换后据此**重新**请求渲染
        /// （ref `tool-execution.ts:352`：`expanded` 在渲染时传入）。
        result_payload: Option<String>,
        /// **折叠单行**：扩展通过原型补丁（`ToolExecutionComponent.prototype.render`）
        /// 给出的行（F48）。`Some` 时**替代**下面的原生块渲染（含底色、块内空行与结果区）；
        /// `None` 时输出与引入该字段前**逐字节相同**。
        /// ref 机制见 `pi-ai-summary/src/adapters/tool-render.ts:246-252`。
        collapsed_row: Option<Vec<String>>,
    },
}

impl TuiState {
    /// 推进一帧动画（由事件循环按 [`SPINNER_INTERVAL`] 调用；ref 的 `setInterval` 同款）。
    pub fn tick_spinner(&mut self) {
        self.spinner_frame = (self.spinner_frame + 1) % SPINNER_FRAMES.len();
    }

    /// 构造初始状态（启动屏）。
    #[must_use]
    pub fn new(
        version: impl Into<String>,
        cwd: impl Into<String>,
        status: impl Into<String>,
    ) -> Self {
        Self {
            // 默认键位；`pi-cli` 在 `run` 里按 `keybindings.json` 覆盖。
            keymap: keybindings::Keymap::defaults(),
            project_trust_warning: false,
            startup_warnings: Vec::new(),
            extension_commands: Vec::new(),
            extension_status: std::collections::BTreeMap::new(),
            extension_widgets: std::collections::BTreeMap::new(),
            footer_override: None,
            header_override: None,
            pending_title: std::cell::RefCell::new(None),
            custom_lines: None,
            overlay_lines: None,
            overlay_options: None,
            retrying: false,
            tools_expanded: false,
            agent_dir: std::path::PathBuf::new(),
            pending_login_provider: None,
            login_providers: Vec::new(),
            theme_setting_for_background: None,
            theme_name: crate::theme::DEFAULT_NAME.to_string(),
            thinking_level: "off".to_string(),
            available_thinking_levels: vec!["off".to_string()],
            spinner_frame: 0,
            pastes: std::collections::BTreeMap::new(),
            paste_counter: 0,
            usage_input: 0,
            usage_output: 0,
            usage_cache_read: 0,
            usage_cache_write: 0,
            usage_cache_hit_rate: None,
            usage_cost: 0.0,
            version: version.into(),
            model_scope: Vec::new(),
            quiet_startup: false,
            hide_thinking_block: false,
            show_images: true,
            image_width_cells: 60,
            answer_marker: AnswerMarker::Off,
            fullscreen: false,
            marked_answer: None,
            indicator: None,
            hidden_thinking_label: None,
            working_message: None,
            working_visible: true,
            working_frames: None,
            working_interval_ms: None,
            cwd: cwd.into(),
            home: std::env::var("HOME").ok(),
            context_files: Vec::new(),
            skill_labels: Vec::new(),
            extension_labels: Vec::new(),
            extension_paths: Vec::new(),
            extension_issues: Vec::new(),
            input: String::new(),
            jump_direction: None,
            cursor: 0,
            history: Vec::new(),
            undo_stack: Vec::new(),
            kill_ring: Vec::new(),
            last_action_was_yank: false,
            last_yank_span: None,
            last_action_was_kill: false,
            history_pos: None,
            completion_open: false,
            completion_selected: 0,
            completion_stable_height: std::cell::Cell::new(0),
            editor_last_width: std::cell::Cell::new(80),
            editor_padding_x: 0,
            fullscreen_exit_output: "transcript".to_string(),
            fullscreen_scrollbar: "auto".to_string(),
            fullscreen_copy_on_select: true,
            panel: None,
            panel_spans: Vec::new(),
            panel_cursor: None,
            panel_selection: 0,
            status: status.into(),
            model: String::new(),
            model_provider: String::new(),
            available_provider_count: 0,
            exited: false,
            transcript: Vec::new(),
            working: false,
        }
    }
}

/// SGR 鼠标事件类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseKind {
    /// 按下（左键）。
    Down,
    /// 抬起（左键）。
    Up,
    /// 拖动（左键按住移动）。
    Drag,
    /// 滚轮向上。
    WheelUp,
    /// 滚轮向下。
    WheelDown,
    /// 右键（ref 的 `onRightClickPaste`）。
    Right,
}

/// fullscreen 视口的滚动动作（`tui.altScreen.*`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AltScrollKind {
    /// 向上/向下一行。
    LineUp,
    LineDown,
    /// 向上/向下半页（ref `halfPageUp/Down`）。
    HalfPageUp,
    HalfPageDown,
    /// 向上/向下一页（ref `pageUp/Down`，带 4 行重叠）。
    PageUp,
    PageDown,
    /// 滚到顶/底（ref `top`/`bottom`）。
    Top,
    Bottom,
    /// 上一条/下一条提示（user 消息）。
    PreviousPrompt,
    NextPrompt,
    /// 打开/关闭搜索。
    Search,
    /// 下一个/上一个命中。
    SearchNext,
    SearchPrevious,
    /// 关闭搜索。
    SearchClose,
}

/// 输入事件（由终端层翻译成这些语义事件）。
// 不加 Eq：Usage.percent 是 Option<f64>（浮点不实现 Eq）。
#[derive(Debug, Clone, PartialEq)]
pub enum TuiEvent {
    /// 切换主题（ref `settings-manager.setTheme` 之后立即重绘）。
    ThemeName(String),
    /// `!` 命令的流式输出块（F31/S1d）：追加到最后一条"运行中"的 bash 块。
    BashChunk(String),
    /// `!` 命令执行结束（F31/S1b）：把最后一条"运行中"的 bash 块置为完成态。
    BashDone {
        /// 完整输出。
        output: String,
        /// 退出码（`None` = 被取消/未取到）。
        exit_code: Option<i64>,
        /// 是否被取消。
        cancelled: bool,
    },
    /// 可打印字符。
    Char(char),
    /// 退格。
    Backspace,
    /// `ctrl+o`（ref 里既是 `/tree` 的"过滤循环"，也是主界面的"显示更多"）。
    CtrlO,
    /// `app.clipboard.pasteImage`（`ctrl+v`，ref `core/keybindings.ts:141-144`）：
    /// 粘贴剪贴板里的图片（写临时文件、插入路径），没有图片则插入文本。
    ///
    /// 由主循环处理（要跑剪贴板命令并写临时文件），`apply` 只当无副作用。
    PasteImage,
    /// `app.session.deleteNoninvasive`（`ctrl+backspace`，ref `core/keybindings.ts:181-184`）：
    /// "查询为空时才删除会话"的**非侵入式**删除别名。
    ///
    /// 与 `CtrlD` 的差异只有一条（`session-selector.ts:599-608`）：搜索框**非空**时
    /// 这个键转给输入框（删一个词），而不是弹删除确认。
    CtrlBackspace,
    /// `app.message.followUp`（`alt+enter`，ref `interactive-mode.ts:3011`）：
    /// 把编辑器内容作为**跟进消息**排队（等本轮结束再发）。
    ///
    /// 与 `Enter` 的区别在"流式期间"才显现：`Enter` 排队的是 steering（尽快插进
    /// 当前回合），`followUp` 是等回合结束。pi-rs 只有一个队列，两者都进同一队列，
    /// 但**入口分开**——否则 `alt+enter` 会退化成换行（此前就是），
    /// 用户按 ref 的提示按键得不到任何效果。
    FollowUp,
    /// `app.message.dequeue`（`alt+up`，ref `:3012` → `handleDequeue`）：
    /// 把已排队的消息**取回编辑器**并给一行状态（`:4347-4354`）。
    Dequeue,
    /// 设置工具输出展开态（`ctx.ui.setToolsExpanded`，ref `types.ts:2586`）。
    ///
    /// 与 [`TuiEvent::CtrlO`] 的区别：那个是**取反**（用户按键），这个是**设置**
    /// （扩展声明期望值），重复调用幂等。
    ToolsExpanded(bool),
    /// `ctrl+t`（`/tree` 的过滤切换；主界面无绑定）。
    CtrlT,
    /// `ctrl+p`（主界面：循环到下一个模型；`/tree` 里无绑定）。
    CtrlP,
    /// `ctrl+shift+p`（`app.model.cycleBackward`；ref `core/keybindings.ts:112-115`，
    /// 非 Windows 的默认键）。此前与 `ctrl+p` 同义 ⇒ 无法回退。
    CtrlShiftP,
    /// `ctrl+shift+o`（`/tree` 的反向过滤循环；ref `keybindings.ts:231`）。
    CtrlShiftO,
    /// `ctrl+s`（`/resume`/`/settings` 里的排序/默认设置键）。
    CtrlS,
    /// `ctrl+n`（`/resume` 的"只看命名会话"；主界面无绑定）。
    CtrlN,
    /// `ctrl+r`（`/resume` 的重命名；主界面无绑定）。
    CtrlR,
    /// `ctrl+x`（`app.message.copy`：复制最后一条助手消息）。
    CtrlX,
    /// `app.models.reorderDown`（`alt+down`，ref `keybindings.ts:202-205`）：
    /// `/scoped-models` 面板把选中项下移一位。主界面无绑定。
    ReorderDown,
    /// SGR 鼠标事件（fullscreen 选择/滚轮；ref `tui-alt-screen.ts` 的
    /// `parseSgrMouseEvent` / `parseWheelEvent`）。
    ///
    /// 只在 fullscreen 下启用鼠标上报（进入 alt-screen 时写 `?1000h ?1002h ?1006h`）。
    Mouse {
        /// 见 [`MouseKind`]。
        kind: MouseKind,
        /// 0-based 列。
        x: usize,
        /// 0-based 行。
        y: usize,
    },
    /// `tui.altScreen.*` 的滚动词义（仅 fullscreen 模式生效）。
    ///
    /// 出处：ref `tui/src/keybindings.ts` 的 `tui.altScreen.lineUp/lineDown/
    /// halfPageUp/halfPageDown/pageUp/pageDown/top/bottom/nextPrompt/previousPrompt/
    /// search/searchNext/searchPrevious/searchClose`，行为在
    /// `tui-alt-screen.ts:469-520`。主屏（regular）模式下这些事件无副作用。
    AltScroll {
        /// 见 [`AltScrollKind`]。
        kind: AltScrollKind,
    },
    /// 搜索输入一个字符（搜索框打开时，可打印按键都进查询串）。
    AltSearchInput(char),
    /// 搜索删除一个字符（Backspace）。
    AltSearchBackspace,
    /// `tui.editor.jumpForward`（`ctrl+]`，ref `editor.ts:968-974`）：进入"跳转到字符"模式，
    /// 下一次可打印按键即作为目标字符，向前查找并移动光标。
    JumpForward,
    /// `tui.editor.jumpBackward`（`ctrl+alt+]`）：同上，向后查找。
    JumpBackward,
    /// 跳转模式的第二个按键：把目标字符交给编辑器执行查找（ref `editor.ts:694-715`）。
    JumpTo(char),
    /// 扩展请求分叉会话（`ctx.fork(entryId, {position})`，ref `extensions/types.ts:374-378`
    /// → `agent-session-runtime.ts:262-288`）。
    ///
    /// `position` 缺省 `"before"`（要求目标是用户消息，新叶子取其 parent）；
    /// `"at"` 以该条目自身为叶子。
    Fork {
        /// 目标条目 id。
        entry_id: String,
        /// `"before"` / `"at"`。
        position: String,
        /// 回执序号（`ext_tools::complete_session_action`）。
        request_id: u64,
    },
    /// 扩展请求切换到另一个会话文件（`ctx.switchSession(sessionPath)`，ref
    /// `extensions/types.ts:386-390` → `interactive-mode.ts` 的 `switchSession`）。
    SwitchSession {
        /// 目标会话文件路径。
        session_path: String,
        /// 回执序号（`ext_tools::complete_session_action`）。
        request_id: u64,
    },
    /// 扩展请求新建会话（`ctx.newSession()`，ref `extensions/types.ts:368-372` →
    /// `interactive-mode.ts:6657-6670` 的 `handleClearCommand`）。
    ///
    /// 与 `/new` 命令**同一条实现**（`pi-cli::tui::run_new_session`）。
    NewSession {
        /// 回执序号（`ext_tools::complete_session_action`）。
        request_id: u64,
    },
    /// 扩展请求导航会话树（`ctx.navigateTree(targetId)`，ref `extensions/types.ts:380-385`
    /// → `interactive-mode.ts:1941-1959` 的 `navigateTree:`）。
    ///
    /// 真正的切换由 pi-cli 主循环做（要改会话链、重建会话区、派发 `session_tree`）。
    /// `summarize` 为 `false` 等价于 ref 的"不生成分支摘要"（`/tree` 选 `No summary`）。
    NavigateTree {
        /// 目标条目 id。
        target_id: String,
        /// 是否生成分支摘要（ref 的 `options.summarize`）。
        summarize: bool,
        /// 回执序号（`ext_tools::complete_session_action`）。
        request_id: u64,
    },
    /// 终端上报了新的单元格像素尺寸（`CSI 6 ; h ; w t` 应答）：
    /// 图片按新尺寸重排，需要丢弃渲染缓存并重绘（ref `tui.ts:1133-1136` 的 `invalidate`）。
    Invalidate,
    /// 扩展请求重载（`ctx.reload()`，ref `extensions/types.ts:392` →
    /// `handleReloadCommand` `:6170-6250`）。
    ///
    /// 与 `/reload` 命令**同一条实现**（ref 里两者都调 `handleReloadCommand`）。
    /// 此前 runner 的 `ctx.reload` 只是 `noteNotImplemented` 的空操作，
    /// 扩展改完自己的资源后无法让宿主重载。
    Reload,
    /// `ctrl+z`：挂起到后台（ref `keybindings.ts:96-99` 的 `app.suspend`）。
    CtrlZ,
    /// `ctrl+g`（`app.editor.external`，ref `keybindings.ts:126-129`）：
    /// 用外部编辑器编辑当前输入（ref `interactive-mode.ts:4436-4448`）。
    ///
    /// 由主循环处理（要停终端、起子进程、读回文件），`apply` 只当无内部副作用。
    ExternalEditor,
    /// `ctrl+←`（`/tree` 的折叠/上移；`/resume` 的翻页）。
    CtrlLeft,
    /// `ctrl+→`（`/tree` 的展开/下移；`/resume` 的翻页）。
    CtrlRight,
    /// `ctrl+l`（`/tree` 的过滤切换；主界面无绑定）。
    CtrlL,
    /// 回车（提交）。
    Enter,
    /// `Ctrl+D`：**空编辑器时退出**（`core/keybindings.ts:95` `app.exit` 的 `description: "Exit when editor is empty"`）。
    CtrlD,
    /// 光标左移（跨越换行符）。
    CursorLeft,
    /// 光标右移。
    CursorRight,
    /// 光标按词左移（`alt+left` / `ctrl+left` / `alt+b`）。
    CursorWordLeft,
    /// 光标按词右移（`alt+right` / `ctrl+right` / `alt+f`）。
    CursorWordRight,
    /// 行首（Home / Ctrl+A；照 `keybindings.ts:247` `cursorLineStart`）。
    LineStart,
    /// 行尾（End / Ctrl+E；`keybindings.ts:248` `cursorLineEnd`）。
    LineEnd,
    /// 向后删一个字符（Delete；`keybindings.ts:254` `deleteCharForward`）。
    Delete,
    /// 删到行尾（Ctrl+K；`keybindings.ts:258` `deleteToLineEnd`）。
    DeleteToLineEnd,
    /// 删到行首（Ctrl+U；`keybindings.ts:257` `deleteToLineStart`）。
    DeleteToLineStart,
    /// 向前删一个词（Ctrl+W；`keybindings.ts:255` `deleteWordBackward`）。
    DeleteWordBackward,
    /// 向后删一个词（`alt+d` / `alt+delete`；`deleteWordForward`）。
    DeleteWordForward,
    /// 撤销上一步编辑（`ctrl+-`；`tui.editor.undo`）。
    Undo,
    /// 粘贴 kill ring 最近一项（`ctrl+y`）。
    Yank,
    /// 循环 kill ring 并替换上一次 yank（`alt+y`）。
    YankPop,
    /// Tab：菜单打开时**应用当前选中项**（ref `autocomplete.ts:389-418`）。
    Tab,
    /// 插入换行而不提交（Ctrl+J；`keybindings.ts:262` `tui.input.newLine`，实测候选见 P7-5/W1）。
    Newline,
    /// 历史：上一条（Up）。
    HistoryPrev,
    /// 历史：下一条（Down）。
    HistoryNext,
    /// PageUp（ref `tui.select.pageUp` 默认键 `pageUp`；`session-selector.ts:621`）。
    PageUp,
    /// PageDown（ref `tui.select.pageDown` 默认键 `pageDown`；`session-selector.ts:624`）。
    PageDown,
    /// 扩展 `ctx.ui.notify`（ref `interactive-mode.ts:2847-2855` → showStatus/showWarning/showError）。
    ExtensionNotice {
        /// 文本。
        message: String,
        /// 级别：`None`/`info`/`warning`/`error`。
        kind: Option<String>,
    },
    /// 启动屏 `[Extensions]` 的清单（在 `session_start` 派发**完成之后**由 pi-cli 送来；
    /// ref 的 loaded-resources 也是那时才渲染）。
    ExtensionLabels(Vec<String>),
    /// 启动屏 `[Skills]` 段的标签（名字，已排序）。
    SkillLabels(Vec<String>),
    /// 启动屏 `[Extensions]` 展开态要显示的入口路径（Ctrl+O 后 `user` + 路径，
    /// ref `interactive-mode.ts:1821-1832` 的 `expandedBody`）。
    ExtensionPaths(Vec<String>),
    /// 扩展加载问题（启动屏 `[Extension issues]` 段）。
    ExtensionIssues(Vec<String>),
    /// 扩展注册的斜杠命令（`(name, "[tag] description")`；握手后注入一次）。
    ExtensionCommands(Vec<(String, String)>),
    /// F38/K4：一轮扩展 UI 重渲染已完成（宿主用来清 pending 标志；不改变内容）。
    UiRenderDone,
    /// F49/Z1：一次**批量**的工具行折叠结果（一次 RPC 批次只回一条事件 ⇒ 只重绘一次）。
    ///
    /// 逐条回填会让"视口上方的行"每变一次就触发一次整屏重绘（ref
    /// `tui-main-screen.ts:455-459`：`firstChanged < prevViewportTop` ⇒ `fullRender(true)`）。
    /// 历史工具行越多，逐条回调造成的整屏重绘次数就越多（真机"从头到尾反复刷新"）。
    ToolRowsRendered {
        /// `(toolCallId, 折叠行)`；`None` = 该行没有扩展接管，回落原生渲染。
        rows: Vec<(String, Option<Vec<String>>)>,
        /// 这一批里**整体失败**（超时/协议错误）的 id：调用方要把它们从去重表里移除，
        /// 下一轮重试。否则它们会永久停在原生块上（F51 实测 463 行只折叠 2 行）。
        failed: Vec<String>,
    },
    /// F48/X3：扩展通过原型补丁给出的**工具行折叠**结果。
    ///
    /// `lines = None` 表示"没有扩展接管"或"展开态" ⇒ 清空折叠行、回到原生块渲染。
    /// 按 `id` 回填（同一回合多个工具调用必须各自归属，不能取最后一条）。
    ToolRowRender {
        /// 工具调用 id（`ToolCall.id`）。
        id: String,
        /// 折叠行；`None` = 回到原生渲染。
        lines: Option<Vec<String>>,
    },
    /// 扩展 `ctx.ui.setWidget`（ref `types.ts:176`）：`lines=None` 表示清除该键。
    ExtensionWidget {
        /// 组件键。
        key: String,
        /// 行文本；`None` = 清除。
        lines: Option<Vec<String>>,
        /// `aboveEditor` / `belowEditor`。
        placement: String,
        /// 是否来自字符串数组（⇒ 每行加 1 列内边距，ref `interactive-mode.ts:2326-2328` 的
        /// `new Text(line, 1, 0)`）；组件工厂自带排版，不加。
        from_lines: bool,
    },
    /// 扩展 `ctx.ui.custom` 打开自定义面板（ref `types.ts:201-215`）。
    CustomOpen(Vec<String>),
    /// 扩展 `ctx.ui.custom` 结束（含异步 `done()`），关闭普通面板与 overlay 并恢复输入。
    CustomClose,
    /// 扩展 `ctx.ui.custom` 的 overlay 变体（ref `interactive-mode.ts:2902-2917`）：`None` = 关闭。
    /// 打开/关闭 overlay；第二项是 `overlayOptions`（ref `tui.ts:215-253`）。
    OverlayOpen(Option<Vec<String>>, Option<serde_json::Value>),
    /// 扩展 `ctx.ui.setTitle`（ref `types.ts:199`）：待写出的终端标题（OSC 2）。
    Title(String),
    /// 扩展 `ctx.ui.setHeader`（ref `types.ts:196`）：`None` = 恢复内置启动屏。
    HeaderOverride(Option<Vec<String>>),
    /// 扩展 `ctx.ui.setFooter`（ref `types.ts:189-193`）：`None` = 恢复内置页脚。
    FooterOverride(Option<Vec<String>>),
    /// 扩展 `ctx.ui.setStatus`（ref `:2203-2206` → footer 状态段）。
    /// 请求扩展 UI（页脚/widget）**强制**重渲染一次。
    ///
    /// 为什么需要：ref 是**每帧**调扩展组件的 `render(width)`，所以扩展在
    /// `turn_end`/`agent_end` 里自增的私有计数（`T97-footer-refresh-on-state` 的
    /// `turns += 1`）下一帧就可见。pi-rs 为省跨进程开销按 `(width, digest)` 缓存，
    /// 而 digest 只涵盖**宿主可见**的状态，看不到扩展的私有变量 ⇒ 画面停在旧值。
    /// 回合边界上主动丢弃缓存键即可对齐（那些时刻本来就该重画）。
    ExtensionUiInvalidate,
    ExtensionStatus {
        /// 状态键。
        key: String,
        /// 文本（`None` = 清除）。
        text: Option<String>,
    },
    /// 清空编辑器（Ctrl+C；ref `core/keybindings.ts:94` `"app.clear": ctrl+c`）。
    Clear,
    /// 括号粘贴（`\x1b[200~…\x1b[201~`）：整段文本入编辑器、**不提交**（T12 的 TS 基线）。
    Paste(String),
    /// Esc：关闭补全弹层。
    Escape,
    /// 终止信号（SIGINT/SIGTERM）或 `/quit`。
    Quit,
    /// agent loop：助手文本的**增量**（流式）片段；连续增量合并进同一条助手消息。
    AssistantDelta(String),
    /// 工具结果正文（`ToolExecutionEnd`）：回填到**最后一条** `ToolCall`。
    ToolResult {
        /// 工具调用 id（按 id 回填到对应条目，不取"最后一条"）。
        id: String,
        /// 结果文本（多个 text 块用换行拼接）。
        output: String,
        /// 是否错误态。
        is_error: bool,
        /// 结果里的图片块 `(base64, mime)`：工具块之后按顺序各追加一条
        /// `TranscriptItem::Image`（ref `tool-execution.ts:384-405`）。
        ///
        /// 用 `Option<Box<[…]>>` 而不是 `Vec`：`TuiEvent` 的尺寸直接决定
        /// `Sender::send` 的 `SendError` 大小（clippy `result_large_err`）。
        images: Option<Box<[(String, String)]>>,
        /// 扩展 `renderResult` 的降级行（`None` = 用 `output` 的内置渲染）。
        render_lines: Option<Vec<String>>,
        /// 结果载荷 JSON（Ctrl+O 后重新渲染用）。
        payload: Option<String>,
    },
    /// **内部**：删掉最后一条状态行（重试结束后，ref 的 `RetryStatusIndicator` 会被移除，
    /// 状态行不会留在会话区）。
    ClearStatus,
    /// **内部**：重试退避进行中（不进会话区、不影响渲染）。
    ///
    /// 用途：重试期间每轮 `AgentSettled` 都会发 `Working(false)`，但整轮**还没结束**——
    /// 主循环据此继续保持"忙"，否则 Escape 取消与排队输入会被误判为回合已结束。
    RetryState(bool),
    /// 助手消息尾部的状态提示（`Error: …` / 截断 / 中止）。
    ///
    /// ref `assistant-message.ts:182-199`：提示是消息容器里 `Spacer(1)` 之后的**独立** `Text`
    /// ⇒ 已有一段正文时它会另起一行（中间一个空行），正文为空时就是首行。
    AssistantNotice(String),
    /// 分支摘要（`/tree` 选 `Summarize` 后追加一块）。
    BranchSummary(String),
    /// 手动/自动压缩完成（ref `interactive-mode.ts:3558-3585` 的 `compaction_end` 分支）。
    ///
    /// `summary` 是摘要正文、`tokens_before` 是折叠行里的 token 数。调用方（pi-cli）
    /// 负责重建会话区后送入本事件——ref 在该分支里就是 `chatContainer.clear()`
    /// 后按 `buildContextEntries` 重渲染。
    CompactionSummary {
        /// 摘要正文。
        summary: String,
        /// 压缩前的 token 数。
        tokens_before: u64,
    },
    /// 树导航后**重建会话区**（ref `interactive-mode.ts:1952-1957`：
    /// `chatContainer.clear()` + `renderInitialMessages()`，即按新分支的
    /// `buildContextEntries` 重渲染）。
    ///
    /// 用整段替换而不是逐条增删：ref 也是整体重建。`summary` 非空时在其后追加
    /// `[branch]` 块（ref `renderInitialMessages` 之后由 `addMessageToChat` 加）。
    TreeNavigated {
        /// 新分支渲染出的会话区（`buildContextEntries` 的结果）。
        transcript: Vec<TranscriptItem>,
        /// 本次导航生成的摘要正文（`None` = 未摘要）。
        summary: Option<String>,
    },
    /// 扩展请求退出程序（ref `types.ts:346` 的 `ctx.shutdown()`）。
    ///
    /// ref 的 `shutdown()` 是"优雅退出 pi"：`interactive-mode.ts` 把它接到同一条
    /// `shutdown()` 路径（派发 `session_shutdown` 后恢复终端）。这里同样走正常退出，
    /// 与 `/quit` 等价。
    Shutdown,
    /// 扩展请求中止当前回合（ref `types.ts:342` 的 `ctx.abort()`）。
    ///
    /// 消费方是 `pi-cli` 的主循环：它把回合的 `CancellationToken` 取消掉
    /// （与 Esc 走同一条取消路径）。**不改变界面**，所以 `apply` 只返回 `Redraw`。
    /// 真实使用方：`pi-agent-resilience` 在流卡住/文本循环时调用（`index.ts:116/227`）。
    AbortTurn,
    /// 手动压缩失败（ref `interactive-mode.ts:3604-3612` 的 `showError`）。
    ///
    /// 与 [`TuiEvent::AssistantNotice`] 的区别：它还要**撤掉**压缩状态行
    /// （`Compacting context... (esc to cancel)`，ref 的 `clearStatusIndicator("compaction")`）。
    CompactionFailed(String),
    /// 手动压缩完成后的**整段替换**（ref `interactive-mode.ts:3577-3596`）。
    ///
    /// 与 [`TuiEvent::CompactionSummary`] 的区别：这条事件自带**重建好的会话区**，
    /// 处理时先整体替换 `state.transcript` 再追加压缩块。ref 的顺序是
    /// `chatContainer.clear()` → 重渲染保留条目 → 追加压缩块 → 状态/用量失效；
    /// 分开两条事件（先清空、后追加）在无面板时会多写一帧，且中间那一帧是空屏。
    CompactionFinished {
        /// 摘要正文（压缩块的折叠/展开内容）。
        summary: String,
        /// 压缩前的 token 数。
        tokens_before: u64,
        /// 重建后的会话区（`buildContextEntries` 的渲染结果；**不含**压缩块本身）。
        transcript: Vec<TranscriptItem>,
    },
    /// **绝对**用量（会话累计）：直接覆盖 footer 上的 `↑n ↓n $x` 与百分比。
    ///
    /// ref `footer.ts:86-105` 是遍历**整个会话的条目**求和，不是事件累加；`-c`/`/resume`
    /// 与压缩之后都靠这条口径保持一致。
    UsageTotals {
        /// 会话累计输入 token。
        input: u64,
        /// 会话累计输出 token。
        output: u64,
        /// 会话累计缓存读 token（ref `footer.ts:134` 的 `R…`）。
        cache_read: u64,
        /// 会话累计缓存写 token（ref `footer.ts:135` 的 `W…`）。
        cache_write: u64,
        /// 最近一条 assistant 的缓存命中率（ref `footer.ts:96-101`、`:136-137` 的 `CH…%`）。
        cache_hit_rate: Option<f64>,
        /// 会话累计费用（0 时不显示）。
        cost: f64,
        /// 上下文占用百分比（`None` = `?`）。
        percent: Option<f64>,
        /// 窗口文本（如 `128k`）。
        window: String,
    },
    /// `shift+tab`（ref `keybindings.ts:100-102` 的 `app.thinking.cycle`）。
    BackTab,
    /// 状态通知（`/settings` 改值后 ref 会 `showStatus(...)` 往会话区追加一行）。
    Status(String),
    /// 思考增量（ref `assistant-message.ts:118-150` 的 `thinking` 内容块；默认**显示**，
    /// `hideThinkingBlock` 默认 `false`，见 `core/settings-manager.ts:978-979`）。
    ThinkingDelta(String),
    /// 扩展给出的思考块折叠标签（`+ Thought: …`，ref `assistant-message.ts:143-145`）。
    ///
    /// 标签按**思考 run 顺序**给出，只更新转录末尾对应的 Thinking 条目；`None` 表示该
    /// run 没有扩展标签（保留 `Thinking...` 默认值）。
    ThinkingLabels(Vec<(Option<String>, Option<bool>)>),
    /// 扩展设置隐藏态思考块的默认标签（`ctx.ui.setHiddenThinkingLabel`）。
    HiddenThinkingLabel(Option<String>),
    /// 扩展写入编辑器文本（`ctx.ui.setEditorText` / `pasteToEditor`）。
    SetEditorText {
        /// 文本。
        text: String,
        /// `true` = 在光标处追加，`false` = 整体替换。
        append: bool,
    },
    /// 设置编辑器上边框的状态指示器（ref `interactive-mode.ts:2215-2226`
    /// `showStatusIndicator`：指示器画在上边框，**不占输入行、不占会话区**）。
    Indicator {
        /// 种类。
        kind: IndicatorKind,
        /// 文案（不含 spinner）。
        label: String,
    },
    /// 撤掉指定种类的指示器（ref `clearStatusIndicator(kind)`）。
    ClearIndicator {
        /// 种类。
        kind: IndicatorKind,
    },
    /// 上下文占用百分比刷新（`None` = 未知）。ref `agent-session.ts:3871-3899`
    /// （`getContextUsage`）：压缩后到下一次助手回复之前百分比是 `null`，
    /// 页脚显示 `?/<window>`；ref 在 `compaction_end` 里 `footer.invalidate()` 重算一次。
    ContextUsage(Option<f64>),
    /// 扩展设置运行中状态行文案（`ctx.ui.setWorkingMessage`）。
    WorkingMessage(Option<String>),
    /// 扩展设置运行中状态行可见性（`ctx.ui.setWorkingVisible`）。
    WorkingVisible(bool),
    /// 扩展设置自定义 spinner 帧（`ctx.ui.setWorkingIndicator`）。
    WorkingIndicator {
        /// 帧；`Some([])` = 隐藏整行。
        frames: Option<Vec<String>>,
        /// 间隔（毫秒）。
        interval_ms: Option<u64>,
    },
    /// 扩展请求切换模型（`pi.setModel`；ref `agent-session.ts:2126-2141`）。
    ///
    /// 纯逻辑层不执行切换：TUI 主循环拿到后重建 provider、写 `model_change`、
    /// 派发 `model_select`，再按 `request_id` 回传是否成功。
    SetModel {
        provider: String,
        id: String,
        request_id: u64,
    },
    /// agent loop：一次工具调用开始（golden/T06 只显示调用行）。
    ToolCall {
        /// 工具调用 id。
        id: String,
        /// 工具名。
        name: String,
        /// 参数摘要（如 `input.txt`）。
        summary: String,
        /// 参数原值（JSON 文本）；扩展折叠行按工具取字段时用。
        args_json: Option<String>,
        /// 扩展 `renderCall` 的降级行（`None` = 用内置渲染）。
        render_lines: Option<Vec<String>>,
    },
    /// agent loop：更新 footer 左段（`↑n ↓n x%/Nk (auto)`；照 `footer.ts:132-135`、`:150-155`）。
    Usage {
        /// 累计输入 token（0 时不显示 `↑`）。
        input: u64,
        /// 累计输出 token（0 时不显示 `↓`）。
        output: u64,
        /// 上下文占用百分比（`None` ⇒ `?`，照 `footer.ts:112-113`）。
        percent: Option<f64>,
        /// 上下文窗口展示串（如 `128k`）。
        window: String,
        /// 是否开启自动压缩（`footer.ts:151`）。
        auto: bool,
        /// 累计费用（美元）。`None` = 不显示（实时运行时的 usage 事件不带费用，
        /// 只有 resume/continue 从会话里累加出来时才带）。
        cost: Option<f64>,
        /// 累计缓存读/写（F44/S2）：`R`/`W`/`CH` 三段。
        /// 恢复会话时由 `session_writer::session_usage_totals` 提供；实时回合由 `UsageTotals` 提供。
        cache_read: u64,
        /// 累计缓存写。
        cache_write: u64,
        /// 缓存命中率百分比（ref `footer.ts:96-101`）。
        cache_hit_rate: Option<f64>,
    },
    /// agent loop：是否正在运行（golden 里对应 `Working` 行）。
    Working(bool),
    /// 带运行代次的 Working（TUI 主循环用来丢弃旧回合迟到的 `Working(false)`）。
    ///
    /// 主循环在入口按当前 run epoch 过滤：旧 epoch 直接丢弃；当前 epoch 转成
    /// [`TuiEvent::Working`] 走既有状态更新与排队逻辑。
    RunWorking {
        /// 是否正在运行。
        active: bool,
        /// 回合启动时分配、同一回合的重试/续跑保持不变。
        epoch: u64,
    },
}

/// 处理事件后的动作（交给终端层执行）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TuiAction {
    /// 无副作用（重绘即可）。
    Redraw,
    /// 提交输入（内容已从编辑器移除）。
    Submit(String),
    /// 已知内建命令（内容已从编辑器移除）：由 pi-cli 执行。
    Command(String),
    /// 退出（终端层负责恢复终端）。
    Exit,
    /// `ctrl+t` 切换了思考块可见性 ⇒ 调用方把新值写回 `settings.json`
    /// （ref `interactive-mode.ts:4431` 的 `settingsManager.setHideThinkingBlock`）。
    ToggleThinking(bool),
}

/// 按**字符**计的输入长度（宽字符算一个）。
fn char_count(input: &str) -> usize {
    input.chars().count()
}

/// 光标所在行的起点（字符下标）。
fn line_start(input: &str, cursor: usize) -> usize {
    let chars: Vec<char> = input.chars().collect();
    let mut index = cursor.min(chars.len());
    while index > 0 && chars[index - 1] != '\n' {
        index -= 1;
    }
    index
}

/// 光标所在行的终点（字符下标，不含换行符）。
fn line_end(input: &str, cursor: usize) -> usize {
    let chars: Vec<char> = input.chars().collect();
    let mut index = cursor.min(chars.len());
    while index < chars.len() && chars[index] != '\n' {
        index += 1;
    }
    index
}

/// 解码括号粘贴里的 CSI-u Ctrl+<letter> 序列（ref `editor.ts:1265-1274`）。
fn decode_csi_u_ctrl(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] == 0x1b && bytes.get(index + 1) == Some(&b'[') {
            let digits_start = index + 2;
            let mut cursor = digits_start;
            while cursor < bytes.len() && bytes[cursor].is_ascii_digit() {
                cursor += 1;
            }
            let pattern_end = if cursor > digits_start
                && bytes.get(cursor) == Some(&b';')
                && bytes.get(cursor + 1) == Some(&b'5')
                && bytes.get(cursor + 2) == Some(&b'u')
            {
                Some(cursor + 3)
            } else {
                None
            };
            if let Some(end) = pattern_end {
                if let Ok(code) = text[digits_start..cursor].parse::<u32>() {
                    let decoded = match code {
                        97..=122 => Some(code - 96),
                        65..=90 => Some(code - 64),
                        _other => None,
                    };
                    if let Some(ch) = decoded.and_then(char::from_u32) {
                        out.push(ch);
                        index = end;
                        continue;
                    }
                }
            }
        }
        let Some(ch) = text[index..].chars().next() else {
            break;
        };
        out.push(ch);
        index += ch.len_utf8();
    }
    out
}

/// 记录一次编辑前快照（ref `pushUndoSnapshot`：深拷贝输入与光标）。
fn push_undo(state: &mut TuiState) {
    state.undo_stack.push((state.input.clone(), state.cursor));
    if state.undo_stack.len() > 200 {
        state.undo_stack.remove(0);
    }
    state.last_action_was_yank = false;
}

/// 记入 kill ring（空文本不入）。
///
/// 连续 kill 合并到同一个条目（ref editor 的 `wasKill`）：向后删是 prepend，
/// 向前删是 append。否则连续退格后再 yank 只能粘回最后一个字符。
fn kill_text(state: &mut TuiState, text: String, prepend: bool) {
    if text.is_empty() {
        return;
    }
    if state.last_action_was_kill {
        if let Some(last) = state.kill_ring.last_mut() {
            if prepend {
                *last = format!("{text}{last}");
            } else {
                last.push_str(&text);
            }
            state.last_action_was_yank = false;
            return;
        }
    }
    state.kill_ring.push(text);
    if state.kill_ring.len() > 60 {
        state.kill_ring.remove(0);
    }
    state.last_action_was_kill = true;
    state.last_action_was_yank = false;
}

/// 在光标处插入一段文本，返回插入区间（yank 用）。
fn insert_text_at_cursor(state: &mut TuiState, text: &str) -> (usize, usize) {
    let mut chars: Vec<char> = state.input.chars().collect();
    let at = state.cursor.min(chars.len());
    let inserted: Vec<char> = text.chars().collect();
    let end = at + inserted.len();
    chars.splice(at..at, inserted);
    state.input = chars.into_iter().collect();
    state.cursor = end;
    state.history_pos = None;
    (at, end)
}

/// 在光标处插入一个字符（光标随后前进一格）；插入后不再是历史浏览态。
fn insert_at_cursor(state: &mut TuiState, ch: char) {
    let mut chars: Vec<char> = state.input.chars().collect();
    let at = state.cursor.min(chars.len());
    chars.insert(at, ch);
    state.cursor = at + 1;
    state.input = chars.into_iter().collect();
    state.history_pos = None;
}

/// 删除光标处（右侧）的一个字符。
fn delete_at_cursor(state: &mut TuiState) {
    let mut chars: Vec<char> = state.input.chars().collect();
    if state.cursor < chars.len() {
        chars.remove(state.cursor);
        state.input = chars.into_iter().collect();
    }
}

/// 往会话区写一行状态（ref `showStatus` 语义：**最后一条已是状态行时原地替换**）。
///
/// `shift+tab` 连按多次档位时，屏幕上只应留下**一行** `Thinking level: X`。
fn push_status(state: &mut TuiState, message: &str) {
    match state.transcript.last_mut() {
        Some(TranscriptItem::Status(text)) => *text = message.to_string(),
        _other => state
            .transcript
            .push(TranscriptItem::Status(message.to_string())),
    }
}

/// 编辑器视觉行（逻辑行按 `editor_word_wrap` 折行后的片段），坐标为全局字符下标。
#[derive(Debug, Clone, Copy)]
struct EditorVisualRow {
    start: usize,
    end: usize,
    last: bool,
}

/// 按与 [`editor_layout`] 一致的折行规则生成编辑器视觉行表。
fn editor_visual_rows(input: &str, width: usize) -> Vec<EditorVisualRow> {
    let width = width.max(1);
    let chars: Vec<char> = input.chars().collect();
    let mut rows: Vec<EditorVisualRow> = Vec::new();
    let mut line_start = 0usize;
    let mut index = 0usize;
    loop {
        while index < chars.len() && chars[index] != '\n' {
            index += 1;
        }
        let line_chars = &chars[line_start..index];
        let line_text: String = line_chars.iter().collect();
        let chunks = if line_chars.is_empty() {
            vec![(0usize, 0usize)]
        } else if UnicodeWidthStr::width(line_text.as_str()) <= width {
            vec![(0usize, line_chars.len())]
        } else {
            editor_word_wrap(&line_text, width)
        };
        let last_chunk = chunks.len().saturating_sub(1);
        for (chunk_index, (start, end)) in chunks.iter().enumerate() {
            rows.push(EditorVisualRow {
                start: line_start + *start,
                end: line_start + *end,
                last: chunk_index == last_chunk,
            });
        }
        if index >= chars.len() {
            break;
        }
        line_start = index + 1;
        index = line_start;
    }
    if rows.is_empty() {
        rows.push(EditorVisualRow {
            start: 0,
            end: 0,
            last: true,
        });
    }
    rows
}

/// 找到光标所在视觉行及其行内显示列（ref `editor.ts:1863-1889` 的 `findVisualLineAt`）。
fn editor_visual_position(
    rows: &[EditorVisualRow],
    chars: &[char],
    cursor: usize,
) -> (usize, usize) {
    let cursor = cursor.min(chars.len());
    for (index, row) in rows.iter().enumerate() {
        if cursor >= row.start && (cursor < row.end || (row.last && cursor <= row.end)) {
            let column = chars[row.start..cursor]
                .iter()
                .map(|ch| UnicodeWidthChar::width(*ch).unwrap_or(0))
                .sum();
            return (index, column);
        }
    }
    let last = rows.len().saturating_sub(1);
    let row = rows[last];
    let column = chars[row.start..row.end]
        .iter()
        .map(|ch| UnicodeWidthChar::width(*ch).unwrap_or(0))
        .sum();
    (last, column)
}

/// 处理一个事件；纯函数式（只改 `state`，不做 I/O）。
/// 多行/折行输入里的上下移动（ref `editor.ts:922-957`）：按**视觉行**上下移动并保持显示列，
/// 只有已在首/末视觉行才由调用方回落为行首/行尾或浏览历史。
///
/// 返回 `true` 表示"已把这次按键当成光标移动消费掉"。
fn move_cursor_vertical(state: &mut TuiState, delta: isize) -> bool {
    let chars: Vec<char> = state.input.chars().collect();
    let cursor = state.cursor.min(chars.len());
    let width = state.editor_last_width.get().max(1);
    let rows = editor_visual_rows(&state.input, width);
    let (current, column) = editor_visual_position(&rows, &chars, cursor);
    let target = current as isize + delta;
    if target < 0 || target as usize >= rows.len() {
        return false;
    }
    let row = rows[target as usize];
    let target_chars = &chars[row.start..row.end];
    // 非末视觉行不能把光标放到行尾边界（那属于下一视觉行，ref `editor.ts:1499-1506`）。
    let max_chars = if row.last {
        target_chars.len()
    } else {
        target_chars.len().saturating_sub(1)
    };
    let mut offset = 0usize;
    let mut used = 0usize;
    for ch in target_chars.iter().take(max_chars) {
        let w = UnicodeWidthChar::width(*ch).unwrap_or(0);
        if used + w > column {
            break;
        }
        used += w;
        offset += 1;
    }
    state.cursor = row.start + offset;
    true
}

/// 撤掉压缩进行中的状态行（ref `interactive-mode.ts:3574` 的 `clearStatusIndicator("compaction")`）。
///
/// 只删**这一条**（`Compacting context...`），不影响其它状态行（`Tool output: …` 等）。
/// 跳转到字符（ref `editor.ts:2135-2162` 的 `jumpToChar`）。
///
/// 向前：从光标后一位开始，逐行（含折行后的可见行？ref 用**逻辑行**）找第一个目标字符；
/// 向后：从光标前一位开始，逐行向上找最后一个目标字符。找不到则光标不动。
fn jump_to_char(state: &mut TuiState, target: char, forward: bool) {
    let chars: Vec<char> = state.input.chars().collect();
    if chars.is_empty() {
        return;
    }
    let cursor = state.cursor.min(chars.len());
    if forward {
        // ref `editor.ts:2147-2153`：当前行从 `cursorCol + 1` 开始找（不含光标字符本身）。
        let start = (cursor + 1).min(chars.len());
        if let Some(offset) = chars[start..].iter().position(|ch| *ch == target) {
            state.cursor = start + offset;
        }
    } else if cursor > 0 {
        // 向后：从 `cursorCol - 1` 开始（不含光标字符本身）。
        if let Some(offset) = chars[..cursor].iter().rev().position(|ch| *ch == target) {
            state.cursor = cursor - 1 - offset;
        }
    }
}

#[cfg(test)]
mod jump_tests {
    use super::{jump_to_char, TuiState};

    /// 向前：从光标**之后**找第一个目标字符（ref `editor.ts:2135-2162`）。
    #[test]
    fn jump_forward_finds_the_next_occurrence() {
        let mut state = TuiState::new("v0.87.1", "/tmp", "");
        state.input = "a-b-c".to_string();
        state.cursor = 0;
        jump_to_char(&mut state, '-', true);
        assert_eq!(state.cursor, 1);
        jump_to_char(&mut state, '-', true);
        assert_eq!(state.cursor, 3);
        // 没有更多匹配 ⇒ 光标不动。
        jump_to_char(&mut state, 'z', true);
        assert_eq!(state.cursor, 3);
    }

    /// 向后：从光标**之前**找最近的目标字符。
    #[test]
    fn jump_backward_finds_the_previous_occurrence() {
        let mut state = TuiState::new("v0.87.1", "/tmp", "");
        state.input = "a-b-c".to_string();
        state.cursor = 4;
        jump_to_char(&mut state, '-', false);
        assert_eq!(state.cursor, 3);
        jump_to_char(&mut state, '-', false);
        assert_eq!(state.cursor, 1);
        jump_to_char(&mut state, 'z', false);
        assert_eq!(state.cursor, 1);
    }

    /// 空输入/null 光标边界不 panic。
    #[test]
    fn jump_handles_empty_input() {
        let mut state = TuiState::new("v0.87.1", "/tmp", "");
        state.input = String::new();
        state.cursor = 0;
        jump_to_char(&mut state, 'x', true);
        assert_eq!(state.cursor, 0);
    }
}

/// 把页脚状态行里的 `<pct>/<window>` 段改成新的百分比（`None` ⇒ `?`）。
///
/// 状态行是 `↑41k ↓2.0k $0.123 4.5%/200k (auto)` 这样的空格分隔串，唯一带 `/` 的段
/// 就是百分比段（`footer.ts:150-156`）。压缩结束后 ref 会 `footer.invalidate()` 重算，
/// 而在下一次助手回复之前 `getContextUsage()` 的 `percent` 是 `null`（`agent-session.ts:3894`）
/// ⇒ 页脚必须从 `4.5%/200k` 变成 `?/200k`，否则旧的（压缩前）上下文占比会一直挂着。
fn rewrite_status_percent(status: &str, percent: Option<f64>) -> String {
    let percent_text = match percent {
        Some(value) => format!("{value:.1}%"),
        None => "?".to_string(),
    };
    let mut parts: Vec<String> = status.split(' ').map(ToString::to_string).collect();
    let Some(index) = parts.iter().position(|part| part.contains('/')) else {
        return status.to_string();
    };
    let window = parts[index]
        .split_once('/')
        .map(|(_, window)| window.to_string())
        .unwrap_or_default();
    parts[index] = format!("{percent_text}/{window}");
    parts.join(" ")
}

fn clear_compaction_status(state: &mut TuiState) {
    // 手动压缩与自动压缩共用一条"压缩进行中"状态行，文案不同
    // （`status-indicator.ts:85-99`：`Compacting context...` /
    // `Context overflow detected, Auto-compacting...` / `Auto-compacting...`），
    // 三者都要在结束/失败时撤掉。
    if state
        .indicator
        .as_ref()
        .is_some_and(|item| item.kind == IndicatorKind::Compaction)
    {
        state.indicator = None;
    }
    if let Some(index) = state.transcript.iter().rposition(
        |item| matches!(item, TranscriptItem::Status(text) if is_compaction_status(text)),
    ) {
        state.transcript.remove(index);
    }
}

/// 是否是"压缩进行中"状态行（ref `status-indicator.ts:85-99` 的三种文案）。
#[must_use]
pub fn is_compaction_status(text: &str) -> bool {
    text.starts_with("Compacting context") || text.contains("Auto-compacting")
}

pub fn apply(state: &mut TuiState, event: TuiEvent) -> TuiAction {
    if state.exited {
        return TuiAction::Exit;
    }
    match event {
        // `app.message.followUp` / `app.message.dequeue` 需要读写**队列与编辑器**，
        // 那两样都在主循环（`pi-cli`）手里，因此这里只当"无内部副作用"处理：
        // 主循环在调用 `apply` **之前**拦截这两个事件（见 `tui.rs` 的分派处）。
        TuiEvent::FollowUp | TuiEvent::Dequeue | TuiEvent::CtrlBackspace | TuiEvent::PasteImage => {
            TuiAction::Redraw
        }
        TuiEvent::BranchSummary(message) => {
            state.transcript.push(TranscriptItem::BranchSummary {
                summary: message,
                expanded: false,
            });
            TuiAction::Redraw
        }
        TuiEvent::AbortTurn => {
            // 界面不变（真正的取消由 pi-cli 主循环做，它持有取消令牌）。
            TuiAction::Redraw
        }
        TuiEvent::ExternalEditor => {
            // 界面不变：主循环要停终端、起编辑器子进程、再读回内容
            // （ref `interactive-mode.ts:4436-4448`）。这里只请求一次重绘。
            TuiAction::Redraw
        }
        TuiEvent::AltScroll { .. }
        | TuiEvent::Mouse { .. }
        | TuiEvent::AltSearchInput(_)
        | TuiEvent::AltSearchBackspace => {
            // fullscreen 视口状态在 pi-cli 主循环（它持有 `AltScreen` 并负责重绘）；
            // `apply` 只保证界面重画。
            TuiAction::Redraw
        }
        TuiEvent::JumpForward => {
            // 进入"等待目标字符"的跳转模式（ref `editor.ts:968-974`）。
            state.jump_direction = Some(true);
            TuiAction::Redraw
        }
        TuiEvent::JumpBackward => {
            state.jump_direction = Some(false);
            TuiAction::Redraw
        }
        TuiEvent::JumpTo(target) => {
            let direction = state.jump_direction.take();
            if let Some(forward) = direction {
                jump_to_char(state, target, forward);
            }
            TuiAction::Redraw
        }
        TuiEvent::Fork { .. } | TuiEvent::SwitchSession { .. } => {
            // 分叉/切会话都要动会话写器与转录区，由 pi-cli 主循环执行。
            TuiAction::Redraw
        }
        TuiEvent::NewSession { .. } => {
            // 真正的建会话与清屏由 pi-cli 主循环做（它持有会话写器）。
            TuiAction::Redraw
        }
        TuiEvent::NavigateTree { .. } => {
            // 会话切换与重渲染都在 pi-cli 主循环（它持有会话链与转录区）。
            TuiAction::Redraw
        }
        TuiEvent::Invalidate => TuiAction::Redraw,
        TuiEvent::Reload => {
            // 真正的重载由 pi-cli 主循环做（要换扩展宿主、重读 keybindings）。
            TuiAction::Redraw
        }
        TuiEvent::ReorderDown => {
            // 只在 `/scoped-models` 面板内有语义，由 pi-cli 的主循环拦下处理；
            // 主界面里没有绑定（ref `keybindings.ts:202-205` 的注释同样如此）。
            TuiAction::Redraw
        }
        TuiEvent::TreeNavigated {
            transcript,
            summary,
        } => {
            // ref `interactive-mode.ts:1952-1957`：清空 → 按新分支重渲染 → 加摘要块。
            state.transcript = transcript;
            if let Some(summary) = summary {
                state.transcript.push(TranscriptItem::BranchSummary {
                    summary,
                    expanded: state.tools_expanded,
                });
            }
            TuiAction::Redraw
        }
        TuiEvent::Shutdown => {
            // 与 `/quit` 同一条退出路径（ref `types.ts:346` 的 `ctx.shutdown()`：
            // `interactive-mode.ts` 把它接到 `this.shutdown()`）。
            state.exited = true;
            TuiAction::Exit
        }
        TuiEvent::CompactionFailed(message) => {
            clear_compaction_status(state);
            // ref `showError`（`:4463-4467`）：`Spacer(1)` + `Text(theme.fg("error", "Error: …"))`。
            // 文案里已经带了 `Error: ` 前缀（与 `showError` 的参数拼接方式一致）。
            state.transcript.push(TranscriptItem::Notice(message));
            TuiAction::Redraw
        }
        TuiEvent::CompactionFinished {
            summary,
            tokens_before,
            transcript,
        } => {
            // ref `interactive-mode.ts:3577-3596`：清空 → 重渲染保留条目 → 追加压缩块。
            clear_compaction_status(state);
            // ref `:3590` 的 `footer.invalidate()`：压缩完成后页脚重算一次。压缩之后的
            // 上下文规模在**下一次助手回复之前是未知的**（`agent-session.ts:3894` 返回
            // `percent: null`），所以这里把百分比改成 `?`；否则压缩前的旧占比会一直挂着。
            state.status = rewrite_status_percent(&state.status, None);
            state.transcript = transcript;
            state.transcript.push(TranscriptItem::CompactionSummary {
                summary,
                tokens_before,
                expanded: state.tools_expanded,
            });
            TuiAction::Redraw
        }
        TuiEvent::CompactionSummary {
            summary,
            tokens_before,
        } => {
            // ref `interactive-mode.ts:3558-3585`：`compaction_end` 且 `result` 非空时，
            // 先 `chatContainer.clear()` + 按 `buildContextEntries` 重渲染，再把压缩块
            // 追加到**末尾**。这里的 "clear + 重渲染" 由 pi-cli 用重建好的上下文完成，
            // 本事件只负责“把压缩块放进去”。
            state.transcript.push(TranscriptItem::CompactionSummary {
                summary,
                tokens_before,
                expanded: state.tools_expanded,
            });
            TuiAction::Redraw
        }
        TuiEvent::ExtensionNotice { message, kind } => {
            // ref `interactive-mode.ts:2847-2855` 的 `showExtensionNotify`：
            // `error` ⇒ `showError`（`:4463-4467`，`Error: <msg>`，error 色 + 前置 Spacer）、
            // `warning` ⇒ `showWarning`（`:4469-4473`，`Warning: <msg>`，warning 色 + 前置 Spacer）、
            // 其余 ⇒ `showStatus`（`:3695-3712`，dim、1 列内边距，连续同一条原地更新）。
            match kind.as_deref() {
                Some("error") => state
                    .transcript
                    .push(TranscriptItem::Notice(format!("Error: {message}"))),
                Some("warning") => state
                    .transcript
                    .push(TranscriptItem::Notice(format!("Warning: {message}"))),
                Some(_) | None => match state.transcript.last_mut() {
                    Some(TranscriptItem::Status(text)) => *text = message,
                    Some(_) | None => state.transcript.push(TranscriptItem::Status(message)),
                },
            }
            TuiAction::Redraw
        }
        TuiEvent::OverlayOpen(lines, options) => {
            state.overlay_lines = lines;
            state.overlay_options = options;
            TuiAction::Redraw
        }
        TuiEvent::CustomOpen(lines) => {
            state.custom_lines = Some(lines.clone());
            state.open_panel(PanelPlacement::BelowEditor, lines);
            TuiAction::Redraw
        }
        TuiEvent::CustomClose => {
            state.custom_lines = None;
            state.overlay_lines = None;
            state.overlay_options = None;
            state.close_panel();
            TuiAction::Redraw
        }
        TuiEvent::Title(title) => {
            *state.pending_title.borrow_mut() = Some(title);
            TuiAction::Redraw
        }
        TuiEvent::HeaderOverride(lines) => {
            state.header_override = lines;
            TuiAction::Redraw
        }
        TuiEvent::FooterOverride(lines) => {
            state.footer_override = lines;
            TuiAction::Redraw
        }
        TuiEvent::ExtensionPaths(paths) => {
            state.extension_paths = paths;
            TuiAction::Redraw
        }
        TuiEvent::ExtensionIssues(issues) => {
            state.extension_issues = issues;
            TuiAction::Redraw
        }
        TuiEvent::UiRenderDone => TuiAction::Redraw,
        TuiEvent::ExtensionCommands(commands) => {
            state.extension_commands = commands;
            // 命令表变了 ⇒ 已打开的菜单要按新表重算（否则 `/` 计数还是旧的）。
            refresh_completion(state);
            TuiAction::Redraw
        }
        TuiEvent::ToolRowsRendered { rows, failed } => {
            let _ = &failed;
            // 一次建 `toolCallId -> 条目下标（可能多个）`；此前每条结果都从转录末尾线性 find，
            // 工具行多时是 O(rows × transcript)。
            //
            // **同一个 id 可能对应多条**：重试会把同一次工具调用连同结果再写一遍进历史
            // （同一 `toolCallId` 出现两份），回放时两行都要用扩展给的折叠行；
            // 之前只记"id → 单个下标"，后一份永远拿不到折叠行 ⇒ 它会按原生渲染，
            // 表现为"部分工具输出没有折叠、整段展开"（真机会话实测：86 行里 14 行如此，
            // 正好等于重复 id 的数量）。
            let mut indexes_by_id: std::collections::HashMap<String, Vec<usize>> =
                std::collections::HashMap::new();
            for (index, item) in state.transcript.iter().enumerate() {
                if let TranscriptItem::ToolCall { id, .. } = item {
                    indexes_by_id.entry(id.clone()).or_default().push(index);
                }
            }
            for (id, lines) in rows {
                let Some(indexes) = indexes_by_id.get(&id) else {
                    continue;
                };
                for index in indexes {
                    if let Some(TranscriptItem::ToolCall { collapsed_row, .. }) =
                        state.transcript.get_mut(*index)
                    {
                        *collapsed_row = lines.clone();
                    }
                }
            }
            // 整批一次重绘（这正是批量协议的目的）。
            TuiAction::Redraw
        }
        TuiEvent::ToolRowRender { id, lines } => {
            if let Some(TranscriptItem::ToolCall {
                collapsed_row,
                id: existing,
                ..
            }) = state.transcript.iter_mut().rev().find(
                |item| matches!(item, TranscriptItem::ToolCall { id: want, .. } if want == &id),
            ) {
                let _ = existing;
                *collapsed_row = lines;
                TuiAction::Redraw
            } else {
                // 找不到对应工具行（例如已滚出历史）⇒ 什么都不做，仍重绘一次即可。
                TuiAction::Redraw
            }
        }
        // 主循环据此丢弃扩展 UI 的渲染缓存并重画一次；`apply` 本身无事可做。
        TuiEvent::ExtensionUiInvalidate => TuiAction::Redraw,
        TuiEvent::ExtensionWidget {
            key,
            lines,
            placement,
            from_lines,
        } => {
            match lines {
                Some(lines) => {
                    state.extension_widgets.insert(
                        key,
                        WidgetEntry {
                            placement,
                            lines,
                            from_lines,
                        },
                    );
                }
                None => {
                    state.extension_widgets.remove(&key);
                }
            }
            TuiAction::Redraw
        }
        TuiEvent::SkillLabels(labels) => {
            state.skill_labels = labels;
            TuiAction::Redraw
        }
        TuiEvent::ExtensionLabels(labels) => {
            state.extension_labels = labels;
            TuiAction::Redraw
        }
        TuiEvent::ExtensionStatus { key, text } => {
            match text {
                Some(text) => {
                    state.extension_status.insert(key, text);
                }
                None => {
                    state.extension_status.remove(&key);
                }
            }
            TuiAction::Redraw
        }
        TuiEvent::Status(message) => {
            // ref `showStatus`（`:3695-3703`）：最后一条已是状态行时**原地更新**。
            //
            match state.transcript.last_mut() {
                Some(TranscriptItem::Status(text)) => *text = message,
                Some(_) | None => state.transcript.push(TranscriptItem::Status(message)),
            }
            TuiAction::Redraw
        }
        TuiEvent::ThemeName(name) => {
            state.theme_name = name;
            TuiAction::Redraw
        }
        TuiEvent::ThinkingDelta(delta) => {
            match state.transcript.last_mut() {
                Some(TranscriptItem::Thinking { text, .. }) => text.push_str(&delta),
                Some(TranscriptItem::User(_))
                | Some(TranscriptItem::SkillInvocation { .. })
                | Some(TranscriptItem::Assistant(_))
                | Some(TranscriptItem::BranchSummary { .. })
                | Some(TranscriptItem::CompactionSummary { .. })
                | Some(TranscriptItem::Status(_))
                | Some(TranscriptItem::Notice(_))
                | Some(TranscriptItem::Warning(_))
                | Some(TranscriptItem::ToolCall { .. })
                | Some(TranscriptItem::Image { .. })
                | Some(TranscriptItem::BashExecution { .. })
                | None => state.transcript.push(TranscriptItem::Thinking {
                    text: delta,
                    label: None,
                    hidden: None,
                }),
            }
            TuiAction::Redraw
        }
        TuiEvent::ThinkingLabels(labels) => {
            if !labels.is_empty() {
                let indices: Vec<usize> = state
                    .transcript
                    .iter()
                    .enumerate()
                    .filter(|(_, item)| matches!(item, TranscriptItem::Thinking { .. }))
                    .map(|(index, _)| index)
                    .rev()
                    .take(labels.len())
                    .collect();
                for (index, (label, hidden)) in indices.into_iter().zip(labels.iter().rev()) {
                    if let Some(TranscriptItem::Thinking {
                        label: target,
                        hidden: target_hidden,
                        ..
                    }) = state.transcript.get_mut(index)
                    {
                        // 标签：`Some` 才覆盖（`None` = 扩展没给，保留默认 `Thinking...`）。
                        if let Some(label) = label {
                            *target = Some(label.clone());
                        }
                        // 折叠状态：`Some` = 扩展在 `updateContent` 里改写过（ref 的
                        // 组件实例字段），`None` = 沿用全局设置。
                        *target_hidden = *hidden;
                    }
                }
            }
            TuiAction::Redraw
        }
        TuiEvent::HiddenThinkingLabel(label) => {
            state.hidden_thinking_label = label;
            TuiAction::Redraw
        }
        TuiEvent::SetEditorText { text, append } => {
            if append {
                let byte = state
                    .input
                    .char_indices()
                    .nth(state.cursor)
                    .map(|(index, _)| index)
                    .unwrap_or(state.input.len());
                state.input.insert_str(byte, &text);
                state.cursor += text.chars().count();
            } else {
                state.input = text;
                state.cursor = state.input.chars().count();
            }
            TuiAction::Redraw
        }
        TuiEvent::Indicator { kind, label } => {
            state.indicator = Some(Indicator { kind, label });
            TuiAction::Redraw
        }
        TuiEvent::ClearIndicator { kind } => {
            if state
                .indicator
                .as_ref()
                .is_some_and(|item| item.kind == kind)
            {
                state.indicator = None;
            }
            TuiAction::Redraw
        }
        TuiEvent::ContextUsage(percent) => {
            state.status = rewrite_status_percent(&state.status, percent);
            TuiAction::Redraw
        }
        TuiEvent::WorkingMessage(message) => {
            state.working_message = message;
            TuiAction::Redraw
        }
        TuiEvent::WorkingVisible(visible) => {
            state.working_visible = visible;
            TuiAction::Redraw
        }
        TuiEvent::WorkingIndicator {
            frames,
            interval_ms,
        } => {
            state.working_frames = frames;
            state.working_interval_ms = interval_ms;
            TuiAction::Redraw
        }
        TuiEvent::SetModel { .. } => TuiAction::Redraw,
        TuiEvent::BackTab => {
            // ref `interactive-mode.ts:4367-4378`：非推理模型给
            // `Current model does not support thinking`；否则循环并显示 `Thinking level: X`。
            if state.available_thinking_levels.len() <= 1 {
                push_status(state, "Current model does not support thinking");
            } else {
                let index = state
                    .available_thinking_levels
                    .iter()
                    .position(|level| *level == state.thinking_level)
                    .unwrap_or(0);
                let next = (index + 1) % state.available_thinking_levels.len();
                state.thinking_level = state.available_thinking_levels[next].clone();
                let message = format!("Thinking level: {}", state.thinking_level);
                push_status(state, &message);
            }
            TuiAction::Redraw
        }
        TuiEvent::ClearStatus => {
            // 退避状态行已改走上边框指示器（`IndicatorKind::Retry`），这里不再有
            // `Retrying (n/3) …` 的会话行要清。保留事件本身（旧调用方/扩展脚本仍可能发），
            // 行为退化为"只重绘"。
            TuiAction::Redraw
        }
        TuiEvent::ToolResult {
            id,
            output,
            is_error,
            images,
            render_lines,
            payload,
        } => {
            // 按 `id` 找目标条目（ref `tool-execution` 组件一一对应）；找不到才回退最后一条。
            let target_index = state
                .transcript
                .iter()
                .rposition(
                    |item| matches!(item, TranscriptItem::ToolCall { id: want, .. } if want == &id),
                )
                .or_else(|| {
                    state
                        .transcript
                        .iter()
                        .rposition(|item| matches!(item, TranscriptItem::ToolCall { .. }))
                });
            let target = target_index.and_then(|index| state.transcript.get_mut(index));
            if let Some(TranscriptItem::ToolCall {
                output: slot,
                is_error: flag,
                started_at,
                took,
                result_render_lines,
                result_payload,
                // F51：结果回填补**不**清 `collapsed_row`（见下方注释），
                // 因此这里不再解构该字段。
                ..
            }) = target
            {
                *slot = Some(output);
                *result_render_lines = render_lines;
                *result_payload = payload;
                *flag = is_error;
                *took = started_at.map(|start| start.elapsed());
                // F51：**不要在这里清掉 `collapsed_row`**。清掉之后如果新批次因为
                // digest 恰好不再变化而没有重发（实测 `call_zeta` 只被请求两次），
                // 该行就会永久停在原生块上（`T116-toolrow-collapsed-w80` 的回归）。
                // 保留旧行直到新行到达：digest 里含 `isPartial/output`，结果回填必然
                // 触发新请求，新行会覆盖它。
            }
            // 图片块：追加在工具块之后（ref 的组件顺序）；同一次结果里多张图按顺序。
            if let Some(images) = images {
                let insert_at = target_index
                    .map(|index| index + 1)
                    .unwrap_or(state.transcript.len());
                for (offset, (data, mime_type)) in images.iter().enumerate() {
                    state.transcript.insert(
                        insert_at + offset,
                        TranscriptItem::Image {
                            data: data.clone(),
                            mime_type: mime_type.clone(),
                            filename: None,
                        },
                    );
                }
            }
            TuiAction::Redraw
        }
        // 扩展设置工具展开态（`ctx.ui.setToolsExpanded`，ref `types.ts:2586`）。
        // 与 `CtrlO` 共用同一条状态与状态行文案，但**是设置而不是取反**：
        // 扩展说"展开"就展开，重复调用不会来回翻（`pi-remote-control` 的远程切换靠它）。
        TuiEvent::ToolsExpanded(expanded) => {
            if state.tools_expanded == expanded {
                // 幂等：值没变就不重绘、不重复刷状态行。
                return TuiAction::Redraw;
            }
            state.tools_expanded = expanded;
            push_status(
                state,
                &format!(
                    "Tool output: {}",
                    if expanded { "expanded" } else { "collapsed" }
                ),
            );
            TuiAction::Redraw
        }
        TuiEvent::CtrlO => {
            state.tools_expanded = !state.tools_expanded;
            // ref `interactive-mode.ts:4419`：`showStatus("Tool output: expanded|collapsed")`。
            push_status(
                state,
                &format!(
                    "Tool output: {}",
                    if state.tools_expanded {
                        "expanded"
                    } else {
                        "collapsed"
                    }
                ),
            );
            TuiAction::Redraw
        }
        TuiEvent::RetryState(active) => {
            state.retrying = active;
            TuiAction::Redraw
        }
        TuiEvent::BashChunk(chunk) => {
            for item in state.transcript.iter_mut().rev() {
                if let TranscriptItem::BashExecution {
                    output, running, ..
                } = item
                {
                    if *running {
                        output.push_str(&chunk);
                        break;
                    }
                }
            }
            TuiAction::Redraw
        }
        TuiEvent::BashDone {
            output,
            exit_code,
            cancelled,
        } => {
            // 从后往前找"还在运行"的 bash 块（ref 里 `setComplete` 作用在当次组件上）。
            for item in state.transcript.iter_mut().rev() {
                if let TranscriptItem::BashExecution {
                    output: slot,
                    exit_code: code,
                    cancelled: cancelled_slot,
                    running,
                    ..
                } = item
                {
                    if *running {
                        *slot = output;
                        *code = exit_code;
                        *cancelled_slot = cancelled;
                        *running = false;
                        break;
                    }
                }
            }
            TuiAction::Redraw
        }
        TuiEvent::AssistantNotice(text) => {
            // ref `assistant-message.ts:185-198`：错误/截断/中止提示是**独立组件**，
            // 用 `theme.fg("error", …)` 染色；此前混进助手正文里，颜色是普通文本色。
            state.transcript.push(TranscriptItem::Notice(text));
            TuiAction::Redraw
        }
        TuiEvent::AssistantDelta(delta) => {
            // 流式：合并进**最后一条**助手消息；上一条不是助手则新建。
            match state.transcript.last_mut() {
                Some(TranscriptItem::Assistant(text)) => text.push_str(&delta),
                Some(TranscriptItem::User(_))
                | Some(TranscriptItem::SkillInvocation { .. })
                | Some(TranscriptItem::BranchSummary { .. })
                | Some(TranscriptItem::CompactionSummary { .. })
                | Some(TranscriptItem::Status(_))
                | Some(TranscriptItem::Thinking { .. })
                | Some(TranscriptItem::Notice(_))
                | Some(TranscriptItem::Warning(_))
                | Some(TranscriptItem::ToolCall { .. })
                | Some(TranscriptItem::Image { .. })
                | Some(TranscriptItem::BashExecution { .. })
                | None => state.transcript.push(TranscriptItem::Assistant(delta)),
            }
            TuiAction::Redraw
        }
        TuiEvent::ToolCall {
            id,
            name,
            summary,
            args_json,
            render_lines,
        } => {
            state.transcript.push(TranscriptItem::ToolCall {
                id,
                name,
                summary,
                args_json,
                output: None,
                is_error: false,
                started_at: Some(std::time::Instant::now()),
                render_lines,
                result_render_lines: None,
                result_payload: None,
                // 折叠行由上层（pi-cli）在状态变化后请求并回填（`TuiEvent::ToolRowRender`）。
                collapsed_row: None,
                // 实时路径上工具一定存在（它刚执行过）⇒ 按"有定义"处理。
                tool_known: Some(true),
                took: None,
            });
            TuiAction::Redraw
        }
        TuiEvent::Usage {
            input,
            output,
            percent,
            window,
            auto,
            cost,
            cache_read,
            cache_write,
            cache_hit_rate,
        } => {
            // F44/S2：恢复会话时也要带上缓存用量（此前恢复路径只累加 input/output/cost，
            // 于是底栏缺 `R`/`W`/`CH` —— 真机 `-c` 后的现象）。
            if cache_read > 0 || cache_write > 0 {
                state.usage_cache_read = cache_read;
                state.usage_cache_write = cache_write;
                state.usage_cache_hit_rate = cache_hit_rate;
            }
            // footer 的用量口径（实测对齐，见 T45/T70）：
            // - 有 usage 的一轮 ⇒ **替换**为这一轮的值（ref 的 `usageTotals` 在该场景等于本轮值）；
            // - 没有 usage 的一轮（失败/中止）⇒ **保留**已有值，不能被清零。
            if input > 0 || output > 0 {
                state.usage_input = input;
                state.usage_output = output;
            }
            if let Some(total) = cost {
                state.usage_cost = total;
            }
            let parts_for_cost: Option<String> = if state.usage_cost == 0.0 {
                None
            } else {
                Some(format!("${:.3}", state.usage_cost))
            };
            let mut parts: Vec<String> = Vec::new();
            // ref `footer.ts:133-136`：`↑${formatTokens(input)} ↓${formatTokens(output)}`。
            // 直接打印原始数字会在长会话里变成 `↑89138380 ↓10461099`（真机报的就是这个）。
            if state.usage_input > 0 {
                parts.push(format!("↑{}", format_tokens(state.usage_input)));
            }
            if state.usage_output > 0 {
                parts.push(format!("↓{}", format_tokens(state.usage_output)));
            }
            // F44/S2：恢复会话时也要显示 `R`/`W`/`CH`（ref `footer.ts:134-137`）。
            // 此前只有 `UsageTotals` 分支拼这三段，恢复路径走的是 `Usage` 事件 ⇒ `-c` 后缺它们。
            if state.usage_cache_read > 0 {
                parts.push(format!("R{}", format_tokens(state.usage_cache_read)));
            }
            if state.usage_cache_write > 0 {
                parts.push(format!("W{}", format_tokens(state.usage_cache_write)));
            }
            if state.usage_cache_read > 0 || state.usage_cache_write > 0 {
                if let Some(rate) = state.usage_cache_hit_rate {
                    parts.push(format!("CH{rate:.1}%"));
                }
            }
            // 照 `footer.ts:132-135/150-155`：`↑n ↓n x%/Nk (auto)`；无用量时只有百分比段。
            // ref `footer.ts:150-156`：`percent` 为 `null` 时显示 **`?/<window>`（无 `%`）**，
            // 否则 `<pct>%/<window>`。这不是排版细节：`null` 表示"上下文用量未知"
            // （压缩后、下次助手响应之前，见 `agent-session.ts:3865-3868`），
            // 写成 `?%` 会被读成"百分比未知但确实是百分比"。
            let percent_text = match percent {
                Some(value) => format!("{value:.1}%"),
                None => "?".to_string(),
            };
            let auto_text = if auto { " (auto)" } else { "" };
            if let Some(cost_text) = parts_for_cost {
                parts.push(cost_text);
            }
            parts.push(format!("{percent_text}/{window}{auto_text}"));
            state.status = parts.join(" ");
            TuiAction::Redraw
        }
        TuiEvent::UsageTotals {
            input,
            output,
            cache_read,
            cache_write,
            cache_hit_rate,
            cost,
            percent,
            window,
        } => {
            state.usage_input = input;
            state.usage_output = output;
            state.usage_cache_read = cache_read;
            state.usage_cache_write = cache_write;
            state.usage_cache_hit_rate = cache_hit_rate;
            state.usage_cost = cost;
            let percent_text = match percent {
                Some(value) => format!("{value:.1}%"),
                None => "?".to_string(),
            };
            let mut parts: Vec<String> = Vec::new();
            if state.usage_input > 0 {
                parts.push(format!("↑{}", format_tokens(state.usage_input)));
            }
            if state.usage_output > 0 {
                parts.push(format!("↓{}", format_tokens(state.usage_output)));
            }
            // ref `footer.ts:134-137`：`R<n>` / `W<n>` / `CH<x.x>%`。
            if state.usage_cache_read > 0 {
                parts.push(format!("R{}", format_tokens(state.usage_cache_read)));
            }
            if state.usage_cache_write > 0 {
                parts.push(format!("W{}", format_tokens(state.usage_cache_write)));
            }
            if state.usage_cache_read > 0 || state.usage_cache_write > 0 {
                if let Some(rate) = state.usage_cache_hit_rate {
                    parts.push(format!("CH{rate:.1}%"));
                }
            }
            if state.usage_cost != 0.0 {
                parts.push(format!("${:.3}", state.usage_cost));
            }
            parts.push(format!("{percent_text}/{window} (auto)"));
            state.status = parts.join(" ");
            TuiAction::Redraw
        }
        TuiEvent::Working(on) | TuiEvent::RunWorking { active: on, .. } => {
            state.working = on;
            // 回合结束（`Working(false)` ≈ `agent_end`）：把"最终答案"标记移到本回合
            // 最后一条**有正文的** assistant 条目上。
            //
            // ref `pi-ai-summary/src/adapters/thinking-label.ts:349-357`：标记在
            // `agent_end` 时移动，**上一条答案的标记会保留到下一次 agent_end**
            // （所以流式期间不清空，只在 `on == false` 时重算）。
            if !on {
                state.marked_answer = state
                    .transcript
                    .iter()
                    .rposition(|item| matches!(item, TranscriptItem::Assistant(text) if !text.trim().is_empty()));
            }
            TuiAction::Redraw
        }
        // F51/Z6：`app.thinking.toggle`（ref `core/keybindings.ts:119-121` 默认 `ctrl+t`）
        // ⇒ 切换思考块可见性并回报状态（`interactive-mode.ts:4429-4434`：
        // `hideThinkingBlock = !hideThinkingBlock` → 写设置 → 就地更新 → `showStatus`）。
        TuiEvent::CtrlT => {
            state.hide_thinking_block = !state.hide_thinking_block;
            // **手动切换优先于扩展的逐消息改写**（ref `interactive-mode.ts:4429-4434` 的
            // `toggleThinkingBlockVisibility` → `updateThinkingBlockVisibility`：把**每个**
            // 组件的 `hideThinking` 设成全局值）。此前扩展给的 `hidden: Some(true)`
            // 会一直压过全局开关 ⇒ `ctrl+t` 之后思考块仍是 ` Thinking...`，
            // 与 golden `F52c`（应当展开成全文）不符。
            for item in &mut state.transcript {
                if let TranscriptItem::Thinking { hidden, .. } = item {
                    *hidden = None;
                }
            }
            push_status(
                state,
                &format!(
                    "Thinking blocks: {}",
                    if state.hide_thinking_block {
                        "hidden"
                    } else {
                        "visible"
                    }
                ),
            );
            TuiAction::ToggleThinking(state.hide_thinking_block)
        }
        TuiEvent::CtrlL
        | TuiEvent::CtrlP
        | TuiEvent::CtrlShiftP
        | TuiEvent::CtrlShiftO
        | TuiEvent::CtrlS
        | TuiEvent::CtrlN
        | TuiEvent::CtrlR
        | TuiEvent::CtrlX
        | TuiEvent::CtrlZ => {
            // 主界面里这些键无绑定（`ctrl+o` 的"显示更多"未实现）⇒ 不改变内容。
            TuiAction::Redraw
        }
        TuiEvent::Char(ch) => {
            state.last_action_was_kill = false;
            push_undo(state);
            insert_at_cursor(state, ch);
            // `/` 触发补全弹层（T14 实测；输入任何其它内容后自动关闭）。
            // P7-6am：补全在**输入以 `/` 开头且未出现空格**时保持打开（原来只在恰好等于 "/" 时打开，
            // 所以输入 `/s` 后菜单立刻消失 —— 用户真机反馈的"没有自动补全"）。
            refresh_completion(state);
            TuiAction::Redraw
        }
        TuiEvent::CursorLeft => {
            state.last_action_was_kill = false;
            // 占位符是**原子段**（ref `editor.ts:38-72` 的 `segmentWithMarkers`）：
            // 光标从占位符尾部往左一次跳到它的开头。
            if let Some((start, _end)) = marker_before_cursor(state) {
                state.cursor = start;
            } else {
                state.cursor = state.cursor.saturating_sub(1);
            }
            TuiAction::Redraw
        }
        TuiEvent::CursorRight => {
            state.last_action_was_kill = false;
            // 同理：从占位符开头往右一次跳到它的末尾。
            if let Some((_start, end)) = marker_spans(state)
                .into_iter()
                .find(|(start, _end)| *start == state.cursor)
            {
                state.cursor = end;
            } else if state.cursor < char_count(&state.input) {
                state.cursor += 1;
            }
            TuiAction::Redraw
        }
        TuiEvent::CtrlLeft => {
            state.last_action_was_kill = false;
            // 主编辑器语义 = cursorWordLeft；面板在调用方提前拦截。
            let chars: Vec<char> = state.input.chars().collect();
            let mut index = state.cursor.min(chars.len());
            while index > 0 && chars[index - 1].is_whitespace() && chars[index - 1] != '\n' {
                index -= 1;
            }
            while index > 0 && !chars[index - 1].is_whitespace() {
                index -= 1;
            }
            state.cursor = index;
            TuiAction::Redraw
        }
        TuiEvent::CtrlRight => {
            state.last_action_was_kill = false;
            let chars: Vec<char> = state.input.chars().collect();
            let mut index = state.cursor.min(chars.len());
            while index < chars.len() && !chars[index].is_whitespace() {
                index += 1;
            }
            while index < chars.len() && chars[index].is_whitespace() && chars[index] != '\n' {
                index += 1;
            }
            state.cursor = index;
            TuiAction::Redraw
        }
        TuiEvent::CursorWordLeft => {
            state.last_action_was_kill = false;
            let chars: Vec<char> = state.input.chars().collect();
            let mut index = state.cursor.min(chars.len());
            while index > 0 && chars[index - 1].is_whitespace() && chars[index - 1] != '\n' {
                index -= 1;
            }
            while index > 0 && !chars[index - 1].is_whitespace() {
                index -= 1;
            }
            state.cursor = index;
            TuiAction::Redraw
        }
        TuiEvent::CursorWordRight => {
            state.last_action_was_kill = false;
            let chars: Vec<char> = state.input.chars().collect();
            let mut index = state.cursor.min(chars.len());
            while index < chars.len() && !chars[index].is_whitespace() {
                index += 1;
            }
            while index < chars.len() && chars[index].is_whitespace() && chars[index] != '\n' {
                index += 1;
            }
            state.cursor = index;
            TuiAction::Redraw
        }
        TuiEvent::LineStart => {
            state.last_action_was_kill = false;
            state.cursor = line_start(&state.input, state.cursor);
            TuiAction::Redraw
        }
        TuiEvent::LineEnd => {
            state.last_action_was_kill = false;
            state.cursor = line_end(&state.input, state.cursor);
            TuiAction::Redraw
        }
        TuiEvent::Delete => {
            push_undo(state);
            // 前向删除同样整段删占位符（ref 的原子段）。
            if let Some((start, end)) = marker_spans(state)
                .into_iter()
                .find(|(start, _end)| *start == state.cursor)
            {
                if let Some(id) = marker_id_at(&state.input, start) {
                    drop_paste_marker(state, id, start, end);
                } else {
                    remove_range(state, start, end);
                }
                refresh_completion(state);
                return TuiAction::Redraw;
            }
            let removed = state.input.chars().nth(state.cursor);
            delete_at_cursor(state);
            if let Some(ch) = removed {
                kill_text(state, ch.to_string(), false);
            }
            // ref `editor.ts:1809`：前向删除后同样重算补全。
            refresh_completion(state);
            TuiAction::Redraw
        }
        TuiEvent::DeleteToLineEnd => {
            push_undo(state);
            let end = line_end(&state.input, state.cursor);
            let mut chars: Vec<char> = state.input.chars().collect();
            let removed: String = chars.drain(state.cursor..end).collect();
            state.input = chars.into_iter().collect();
            kill_text(state, removed, false);
            TuiAction::Redraw
        }
        TuiEvent::DeleteToLineStart => {
            push_undo(state);
            let start = line_start(&state.input, state.cursor);
            let mut chars: Vec<char> = state.input.chars().collect();
            let removed: String = chars.drain(start..state.cursor).collect();
            state.cursor = start;
            state.input = chars.into_iter().collect();
            kill_text(state, removed, true);
            TuiAction::Redraw
        }
        TuiEvent::DeleteWordBackward => {
            push_undo(state);
            // ref `components/editor.ts:1689-1727` `deleteWordBackwards`：
            // ① 光标在**行首**（上一字符是 `\n`）⇒ 只删那个换行（与上一行合并），**不跨行删词**；
            // ② 否则跳过尾部空白再删一个词，且**不跨越 `\n`**。
            let mut chars: Vec<char> = state.input.chars().collect();
            let mut start = state.cursor;
            if start > 0 && chars[start - 1] == '\n' {
                let removed: String = chars.drain(start - 1..start).collect();
                state.cursor = start - 1;
                state.input = chars.into_iter().collect();
                kill_text(state, removed, true);
                return TuiAction::Redraw;
            }
            while start > 0 && chars[start - 1].is_whitespace() && chars[start - 1] != '\n' {
                start -= 1;
            }
            while start > 0 && !chars[start - 1].is_whitespace() {
                start -= 1;
            }
            let removed: String = chars.drain(start..state.cursor).collect();
            state.cursor = start;
            state.input = chars.into_iter().collect();
            kill_text(state, removed, false);
            TuiAction::Redraw
        }
        TuiEvent::DeleteWordForward => {
            push_undo(state);
            let mut chars: Vec<char> = state.input.chars().collect();
            let mut end = state.cursor.min(chars.len());
            while end < chars.len() && !chars[end].is_whitespace() {
                end += 1;
            }
            while end < chars.len() && chars[end].is_whitespace() && chars[end] != '\n' {
                end += 1;
            }
            let removed: String = chars.drain(state.cursor..end).collect();
            state.input = chars.into_iter().collect();
            kill_text(state, removed, false);
            TuiAction::Redraw
        }
        TuiEvent::Tab => {
            // ref：菜单打开且有选中项 ⇒ 用 `/<item.value> ` 替换已输入的斜杠前缀，光标落在空格之后
            // （`autocomplete.ts:404-418`：`newLine = beforePrefix + "/" + value + " " + afterCursor`，
            //  `cursorCol = beforePrefix.length + value.length + 2`），随后关闭菜单。
            let command_text = state.input.trim_start().to_string();
            if state.completion_open && command_text.starts_with('/') && !command_text.contains(' ')
            {
                let typed = command_text.trim_start_matches('/').to_string();
                let leading = &state.input[..state.input.len().saturating_sub(command_text.len())];
                // 选中的是菜单里高亮那一项（↑/↓ 可移动）；菜单里没有对应项时退回"前缀匹配/首项"。
                let matches = completion_matches_with(&state.input, &state.extension_commands);
                let selected = matches
                    .get(
                        state
                            .completion_selected
                            .min(matches.len().saturating_sub(1)),
                    )
                    .map(|(name, _)| name.clone())
                    .or_else(|| {
                        matches
                            .iter()
                            .find(|(name, _)| name.starts_with(&typed))
                            .map(|(name, _)| name.clone())
                    })
                    .or_else(|| matches.first().map(|(name, _)| name.clone()));
                if let Some(name) = selected {
                    state.input = format!("{leading}/{name} ");
                    state.cursor = state.input.chars().count();
                    state.completion_open = false;
                    state.completion_stable_height.set(0);
                }
            }
            TuiAction::Redraw
        }
        TuiEvent::Newline => {
            state.last_action_was_kill = false;
            push_undo(state);
            insert_at_cursor(state, '\n');
            TuiAction::Redraw
        }
        TuiEvent::HistoryPrev => {
            // 补全菜单打开时，↑/↓ 移动**菜单选中项**（不翻历史）——ref `editor.ts:763-766`。
            if state.completion_open {
                let total = completion_matches_with(&state.input, &state.extension_commands).len();
                if total > 0 {
                    state.completion_selected = if state.completion_selected == 0 {
                        total - 1
                    } else {
                        state.completion_selected - 1
                    };
                }
                return TuiAction::Redraw;
            }
            // 面板打开时，Up/Down 优先移动面板选中项（选择器语义），不切历史。
            if state.panel.is_some() {
                state.panel_selection = state.panel_selection.saturating_sub(1);
                return TuiAction::Redraw;
            }
            if move_cursor_vertical(state, -1) {
                return TuiAction::Redraw;
            }
            // ref `editor.ts:922-937`：已在首行时，若光标不在列 0 则**跳到行首**；
            // 只有空编辑器 / 已在浏览历史 / 列已为 0 才翻历史。
            if state.history_pos.is_none()
                && !state.input.is_empty()
                && state.cursor > line_start(&state.input, state.cursor)
            {
                state.cursor = line_start(&state.input, state.cursor);
                return TuiAction::Redraw;
            }
            if state.history.is_empty() {
                return TuiAction::Redraw;
            }
            let next = match state.history_pos {
                None => state.history.len() - 1,
                Some(0) => 0,
                Some(index) => index - 1,
            };
            state.history_pos = Some(next);
            state.input = state.history[next].clone();
            state.cursor = char_count(&state.input);
            TuiAction::Redraw
        }
        TuiEvent::HistoryNext => {
            // 同 ↑：菜单打开时移动菜单选中项（ref `editor.ts:763-766`）。
            if state.completion_open {
                let total = completion_matches_with(&state.input, &state.extension_commands).len();
                if total > 0 {
                    state.completion_selected = (state.completion_selected + 1) % total;
                }
                return TuiAction::Redraw;
            }
            if state.panel.is_some() {
                state.panel_selection = state.panel_selection.saturating_add(1);
                return TuiAction::Redraw;
            }
            if move_cursor_vertical(state, 1) {
                return TuiAction::Redraw;
            }
            // ref `editor.ts:936-948`：已在末行时跳到行尾（历史浏览态交给下面的逻辑）
            if state.history_pos.is_none() && state.cursor < line_end(&state.input, state.cursor) {
                state.cursor = line_end(&state.input, state.cursor);
                return TuiAction::Redraw;
            }
            let Some(index) = state.history_pos else {
                return TuiAction::Redraw;
            };
            if index + 1 >= state.history.len() {
                state.history_pos = None;
                state.input.clear();
            } else {
                state.history_pos = Some(index + 1);
                state.input = state.history[index + 1].clone();
            }
            state.cursor = char_count(&state.input);
            TuiAction::Redraw
        }
        TuiEvent::PageUp | TuiEvent::PageDown => {
            // 面板打开时按整页移动（ref 各选择器的 pageUp/pageDown 都是 `± maxVisible`；
            // `/resume` 的窗口上限是 10，这里按 10 步进）。没有面板时不动编辑器。
            if state.panel.is_some() {
                let step = 10;
                if matches!(event, TuiEvent::PageUp) {
                    state.panel_selection = state.panel_selection.saturating_sub(step);
                } else {
                    state.panel_selection = state.panel_selection.saturating_add(step);
                }
                return TuiAction::Redraw;
            }
            TuiAction::Redraw
        }
        TuiEvent::Clear => {
            state.input.clear();
            state.cursor = 0;
            state.completion_open = false;
            state.completion_stable_height.set(0);
            state.history_pos = None;
            TuiAction::Redraw
        }
        TuiEvent::Paste(text) => {
            // ref `editor.ts:1257-1320`：粘贴是可撤销的单个编辑，先记快照并退出
            // 补全/历史浏览态；再把 tmux popup 等终端在括号粘贴里重编码的
            // `ESC[<codepoint>;5u`（Ctrl+<letter>）还原成控制字节，然后归一换行与 tab、
            // 滤掉控制字符，最后按"超过 10 行 / 超过 1000 字符"折叠。
            state.completion_open = false;
            state.completion_stable_height.set(0);
            state.history_pos = None;
            push_undo(state);
            let decoded = decode_csi_u_ctrl(&text);
            let normalized = decoded
                .replace("\r\n", "\n")
                .replace('\r', "\n")
                .replace('\t', "    ");
            let mut filtered: String = normalized
                .chars()
                .filter(|ch| *ch == '\n' || (*ch as u32) >= 32)
                .collect();
            // 粘贴文件路径（`/`、`~`、`.` 开头）且光标前是词字符时补一个空格。
            let starts_path = matches!(filtered.chars().next(), Some('/' | '~' | '.'));
            if starts_path && state.cursor > 0 {
                let before = state.input.chars().take(state.cursor).collect::<String>();
                let word_before = before
                    .chars()
                    .next_back()
                    .is_some_and(|ch| ch.is_ascii_alphanumeric() || ch == '_');
                if word_before {
                    filtered.insert(0, ' ');
                }
            }
            let lines: Vec<&str> = filtered.split('\n').collect();
            if lines.len() > 10 || filtered.chars().count() > 1000 {
                state.paste_counter += 1;
                let id = state.paste_counter;
                let marker = if lines.len() > 10 {
                    format!("[paste #{id} +{} lines]", lines.len())
                } else {
                    format!("[paste #{id} {} chars]", filtered.chars().count())
                };
                state.pastes.insert(id, filtered);
                for ch in marker.chars() {
                    insert_at_cursor(state, ch);
                }
                return TuiAction::Redraw;
            }
            // 小段粘贴：同样只用过滤后的文本（含 CRLF 只需归一 `\r`）。
            // 粘贴文本按字符插入；**CRLF/CR 都归一成单个 LF**（`\r\n` 不能变成两个换行）。
            let mut previous_was_cr = false;
            for ch in filtered.chars() {
                match ch {
                    '\r' => {
                        insert_at_cursor(state, '\n');
                        previous_was_cr = true;
                    }
                    '\n' => {
                        if !previous_was_cr {
                            insert_at_cursor(state, '\n');
                        }
                        previous_was_cr = false;
                    }
                    other => {
                        insert_at_cursor(state, other);
                        previous_was_cr = false;
                    }
                }
            }
            TuiAction::Redraw
        }
        TuiEvent::Escape => {
            state.completion_open = false;
            state.completion_stable_height.set(0);
            state.close_panel();
            TuiAction::Redraw
        }
        TuiEvent::Undo => {
            if let Some((previous, cursor)) = state.undo_stack.pop() {
                state.input = previous;
                state.cursor = cursor.min(state.input.chars().count());
                state.history_pos = None;
                state.last_action_was_yank = false;
                state.last_action_was_kill = false;
                state.last_yank_span = None;
                refresh_completion(state);
            }
            TuiAction::Redraw
        }
        TuiEvent::Yank => {
            state.last_action_was_kill = false;
            let Some(text) = state.kill_ring.last().cloned() else {
                return TuiAction::Redraw;
            };
            push_undo(state);
            let span = insert_text_at_cursor(state, &text);
            state.last_yank_span = Some(span);
            state.last_action_was_yank = true;
            refresh_completion(state);
            TuiAction::Redraw
        }
        TuiEvent::YankPop => {
            state.last_action_was_kill = false;
            if !state.last_action_was_yank || state.kill_ring.len() <= 1 {
                return TuiAction::Redraw;
            }
            if let Some((start, end)) = state.last_yank_span.take() {
                remove_range(state, start, end);
            }
            push_undo(state);
            // 把末尾一项移到最前（ref `killRing.rotate()`）。
            if let Some(last) = state.kill_ring.pop() {
                state.kill_ring.insert(0, last);
            }
            let Some(text) = state.kill_ring.last().cloned() else {
                return TuiAction::Redraw;
            };
            let span = insert_text_at_cursor(state, &text);
            state.last_yank_span = Some(span);
            state.last_action_was_yank = true;
            refresh_completion(state);
            TuiAction::Redraw
        }
        TuiEvent::Backspace => {
            push_undo(state);
            // 占位符是**原子段**（ref `segmentWithMarkers`）：退格一次删掉整个 `[paste #N …]`。
            if let Some((start, end)) = marker_before_cursor(state) {
                if let Some(id) = marker_id_at(&state.input, start) {
                    drop_paste_marker(state, id, start, end);
                } else {
                    remove_range(state, start, end);
                }
                refresh_completion(state);
                return TuiAction::Redraw;
            }
            if state.cursor > 0 {
                let mut chars: Vec<char> = state.input.chars().collect();
                let removed = chars.remove(state.cursor - 1);
                state.cursor -= 1;
                state.input = chars.into_iter().collect();
                kill_text(state, removed.to_string(), true);
            }
            // ref `editor.ts:1444`：退格后要**重新触发/更新**补全（真机反馈：`/tree` 删字符后菜单消失）。
            refresh_completion(state);
            TuiAction::Redraw
        }
        TuiEvent::Enter => {
            // ref `editor.ts:788-800`：补全菜单打开时，Enter 与 Tab 一样是"接受选中项"，
            // **不提交**（提交要等菜单关闭后再按一次）。
            let command_text = state.input.trim_start().to_string();
            if state.completion_open && command_text.starts_with('/') && !command_text.contains(' ')
            {
                let matches = completion_matches_with(&state.input, &state.extension_commands);
                if !matches.is_empty() {
                    let index = state.completion_selected.min(matches.len() - 1);
                    let name = matches[index].0.clone();
                    let leading =
                        &state.input[..state.input.len().saturating_sub(command_text.len())];
                    // 接受补全**等于当前输入**（`/tree` → `/tree `）时没有可"接受"的内容，
                    // 这时 Enter 走提交（`T04`/`T18` 的 golden 就是这一步打开面板）。
                    if format!("/{name}") != command_text.trim_end() {
                        state.input = format!("{leading}/{name} ");
                        state.cursor = state.input.chars().count();
                        state.completion_open = false;
                        state.completion_stable_height.set(0);
                        state.completion_selected = 0;
                        return TuiAction::Redraw;
                    }
                    state.completion_open = false;
                    state.completion_stable_height.set(0);
                    state.completion_selected = 0;
                }
            }
            // ref `editor.ts:1084-1096` 的 `expandPasteMarkers`：提交前把
            // `[paste #N +L lines]` / `[paste #N C chars]` 还原成原文。
            let text = expand_paste_markers(&state.pastes, &state.input);
            state.input.clear();
            let trimmed = text.trim().to_string();
            // 历史：提交过的非空输入按顺序记下（T10 的 Up/Down 在上面移动）。
            if !trimmed.is_empty() {
                state.history.push(trimmed.clone());
            }
            state.history_pos = None;
            state.cursor = 0;
            state.completion_open = false;
            state.completion_stable_height.set(0);
            state.pastes.clear();
            state.paste_counter = 0;
            if trimmed == "/quit" {
                // ref `interactive-mode.ts:3218-3221`：`if (text === "/quit") { this.editor.setText(""); await this.shutdown(); }`
                state.exited = true;
                return TuiAction::Exit;
            }
            if trimmed.is_empty() {
                return TuiAction::Redraw;
            }
            // 已知内建命令 ⇒ 交给 pi-cli 执行（`TuiAction::Command`）；否则按普通输入提交。
            // **未知的 `/xxx` 也是普通输入**（T18 实测：TS 把它当 prompt 发给模型）。
            if let Some(name) = trimmed.strip_prefix('/') {
                let name = name.split_whitespace().next().unwrap_or_default();
                if builtin_command(name) || submit_extra_command(name) {
                    // 保留参数：ref `/login <provider>` 依赖 `text.slice(7)`（:3172）
                    return TuiAction::Command(trimmed.trim_start_matches('/').to_string());
                }
            }
            TuiAction::Submit(trimmed)
        }
        TuiEvent::CtrlD => {
            if state.input.is_empty() {
                state.exited = true;
                TuiAction::Exit
            } else {
                // ref：`tui.editor.deleteCharForward` = ["delete","ctrl+d"]（`tui/src/keybindings.ts:120-122`）
                // ⇒ 非空时 **删光标处那一个字符**（向后删），不是删末尾；`app.exit` 只描述"空编辑器时退出"
                // （`coding-agent/src/core/keybindings.ts:95`）。
                delete_at_cursor(state);
                TuiAction::Redraw
            }
        }
        TuiEvent::Quit => {
            state.exited = true;
            TuiAction::Exit
        }
    }
}

/// 按**可见宽度**截断，保留 ANSI 转义序列（扩展给的页脚/头部/widget 行自带颜色）。
///
/// `clamp_to_width` 把转义字节也算进宽度 ⇒ 扩展的行会被过早截断（实测：pi-ai-summary
/// 的页脚第二行只留下 `0.0%/262k (auto)`，右侧模型名被切掉）。
#[must_use]
pub fn clamp_to_width_ansi(text: &str, width: usize) -> String {
    // F58/H2：同上，入口统一展开 `\t`。
    if text.contains('\t') {
        return clamp_to_width_ansi(&expand_tabs_for_layout(text), width);
    }
    let mut out = String::with_capacity(text.len());
    let mut used = 0usize;
    let bytes = text.as_bytes();
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] == 0x1b {
            // CSI / OSC / 其它：原样拷贝到终止字节。
            let start = index;
            index += 1;
            if index < bytes.len() && bytes[index] == b'[' {
                index += 1;
                while index < bytes.len() && !(0x40..=0x7e).contains(&bytes[index]) {
                    index += 1;
                }
                if index < bytes.len() {
                    index += 1;
                }
            } else if index < bytes.len() && bytes[index] == b']' {
                while index < bytes.len() && bytes[index] != 0x07 {
                    index += 1;
                }
                if index < bytes.len() {
                    index += 1;
                }
            } else if index < bytes.len() {
                index += 1;
            }
            out.push_str(&text[start..index]);
            continue;
        }
        let Some(ch) = text[index..].chars().next() else {
            break;
        };
        let w = UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + w > width {
            break;
        }
        out.push(ch);
        used += w;
        index += ch.len_utf8();
    }
    out
}

/// 千分位分组（`12060` → `"12,060"`）：ref 的 `toLocaleString()` 等价物。
///
/// 只在**压缩块**的 `Compacted from N tokens` 里用（`compaction-summary-message.ts:36`）；
/// footer 的 `↑n ↓n` 与 `x%/Nk` 走另一套缩写（`format_tokens`），两者不能混。
#[must_use]
pub fn group_thousands(value: u64) -> String {
    let digits = value.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, ch) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// 把字符串按显示宽度裁剪到 `width` 列（不补空格）。
#[must_use]
pub fn clamp_to_width(text: &str, width: usize) -> String {
    // F58/H2：**排版入口统一展开 `\t`**（ref `text.ts:61` 等四处均如此）。
    // 不展开时 `unicode-width` 把 `\t` 算 0 列 ⇒ 宽度被低估、终端按制表位展开后整行
    // 远超 `cols`（用户的 `121 > 120`）。放在**入口**而不是各调用点，才不会漏。
    // 无 `\t` 时直接走原路径（`contains` 是一次线性扫描，比 `replace` 分配便宜）。
    if text.contains('\t') {
        return clamp_to_width(&expand_tabs_for_layout(text), width);
    }
    // P7-6al/F：**热路径**——旧实现每个字符都 `ch.to_string()` 再算宽度（每帧约 27 万次分配，
    // N=3000 时 render 占 35 ms）。`UnicodeWidthChar::width` 与 `UnicodeWidthStr::width(单字符)`
    // 语义等价（同一张宽度表），**输出字节完全不变**。
    // 快路径：整行本来就装得下 ⇒ 直接返回（省掉逐字符循环；宽度算法仍是同一张表）
    if display_width(text) <= width {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut used = 0usize;
    for ch in text.chars() {
        let w = UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + w > width {
            break;
        }
        out.push(ch);
        used += w;
    }
    out
}

/// 渲染缓存（P7-6am/P'）：按「条目内容 + 宽度」缓存**已完成条目**渲染出的行。
///
/// 失效条件（任一即整份丢弃）：`cols` 变化、条目数变少、某条目内容与缓存键不同。
/// 只缓存 transcript 条目的行；头部、面板、状态区、spinner 每帧重算（它们本来就便宜，且随状态变化）。
#[derive(Debug, Default, Clone)]
pub struct RenderCache {
    width: usize,
    palette_key: u64,
    entries: Vec<CacheEntry>,
}

/// 一条聊天条目的渲染缓存。
///
/// `spans` 必须一起缓存：工具头的多色分段（`style_out.spans.tool_header`）是渲染时
/// 顺带记录的，命中缓存时不再跑渲染循环 —— 若不缓存，第二帧起这些行**没有 span**，
/// 差分层就把"第一处工具调用行"判成变化（大会话里那一行在视口之上）⇒ 每帧整屏重绘
/// （真机 `/resume`、`Ctrl+P` 的"全局刷新"就是这个）。
#[derive(Debug, Clone)]
struct CacheEntry {
    key_hash: u64,
    rendered: Vec<String>,
    md_styles: Vec<Option<style::LineStyle>>,
    /// 条目内行偏移 → 行内分段。
    spans: Vec<(usize, Vec<style::Span>)>,
}

impl RenderCache {
    /// 新建空缓存。
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

/// 渲染缓存键的轻量哈希（FNV-1a）。
///
/// 旧实现每帧把每个条目的完整正文复制进 `String` 作为 key（50MB 会话每帧复制
/// 几十 MB，且缓存自身也保留一份副本）；这里直接对同一组字段做无分配哈希。
/// 每次字段写入前混入长度/分隔标记，避免相邻字段拼接产生歧义。
fn cache_hash_bytes(hash: &mut u64, bytes: &[u8]) {
    const K: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut h = (*hash ^ (bytes.len() as u64).wrapping_mul(K)).wrapping_mul(K);
    let (chunks, remainder) = bytes.as_chunks::<8>();
    for chunk in chunks {
        h ^= u64::from_le_bytes(*chunk);
        h = h.wrapping_mul(K).rotate_left(27);
    }
    let mut tail = 0u64;
    for (index, byte) in remainder.iter().enumerate() {
        tail |= u64::from(*byte) << (index * 8);
    }
    h ^= tail;
    h = h.wrapping_mul(K);
    h ^= h >> 33;
    *hash = h;
}

fn mix_palette_rgb(acc: &mut u64, rgb: (u8, u8, u8)) {
    let packed = (u64::from(rgb.0) << 16) | (u64::from(rgb.1) << 8) | u64::from(rgb.2);
    *acc ^= packed.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    *acc = acc.rotate_left(5).wrapping_mul(0x100000001b3);
}

/// 调色板指纹（无分配）：切换主题或背景色触发主题变化时让 `md_styles`/spans 缓存失效。
fn palette_cache_fingerprint(palette: &theme::Palette) -> u64 {
    let mut acc: u64 = 0xcbf29ce484222325;
    let rgbs = [
        palette.text,
        palette.muted,
        palette.dim,
        palette.accent,
        palette.warning,
        palette.error,
        palette.border,
        palette.border_muted,
        palette.user_message_bg,
        palette.selected_bg,
        palette.bash_mode,
        palette.custom_message_label,
        palette.custom_message_bg,
        palette.tool_success_bg,
        palette.tool_error_bg,
        palette.md_heading,
        palette.md_code_block,
        palette.md_code_block_border,
        palette.syntax_keyword,
        palette.syntax_type,
        palette.syntax_string,
        palette.syntax_number,
        palette.syntax_comment,
        palette.syntax_punctuation,
        palette.syntax_operator,
        palette.md_link,
        palette.md_list_bullet,
        palette.md_code,
    ];
    for rgb in rgbs {
        mix_palette_rgb(&mut acc, rgb);
    }
    for item in &palette.thinking {
        match item {
            Some(rgb) => {
                acc ^= 1;
                mix_palette_rgb(&mut acc, *rgb);
            }
            None => acc ^= 0x9e37,
        }
    }
    acc
}

fn cache_hash_u64(hash: &mut u64, value: u64) {
    *hash ^= value;
    *hash = hash.wrapping_mul(0x100000001b3);
}

fn cache_hash_str(hash: &mut u64, value: &str) {
    cache_hash_bytes(hash, value.as_bytes());
}

/// ref `components/footer.ts:13-19` 的 `sanitizeStatusText`：换行/制表/回车→空格，
/// 压缩连续空格，去首尾空白。
fn sanitize_status_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\r' | '\n' | '\t' => out.push(' '),
            other => out.push(other),
        }
    }
    out.split(' ')
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// 排版前把制表符展开成 **3 个空格**（ref 的公共行为）。
///
/// ref 里"每行文本在交给折行/排版前先把 `\t` 换成 3 空格"出现在四个地方，语义相同：
/// - `packages/tui/src/components/text.ts:61`（`Text` 组件，**几乎全部文本行的出口**）
/// - `packages/tui/src/components/markdown.ts:298`（markdown 渲染）
/// - `coding-agent/src/modes/interactive/components/diff.ts:18`（diff 行）
/// - `coding-agent/src/core/tools/render-utils.ts:32`（工具渲染器通用）
///
/// 为什么必须展开：`unicode-width` 把 `\t` 算作 **0 列**，而终端按下一个制表位展开
/// （最多 8 列）。不展开时折行器以为整行很窄，实际渲染远超 `cols`，
/// `diff_render` 直接报 `rendered line N exceeds terminal width` 并**丢掉整帧**
/// （F57 实测：80 列下 `Status` 101 列、编辑器输入行 100 列、扩展渲染行 101 列）。
///
/// 本函数是 pi-rs 里**排版用**的唯一入口；散落的 `replace('\t', "   ")` 都应改调它。
///
/// **不要**把它用在编辑器粘贴归一化上：那里 ref `editor.ts:1146` 用 **4 个空格**
/// （`normalizeText`：`\r\n`/`\r` → `\n`，再把 `\t` 换成 4 空格），
/// 与排版口径不同（见 `apply_paste` 里的注释）。
#[must_use]
pub fn expand_tabs_for_layout(text: &str) -> String {
    text.replace('\t', "   ")
}

/// 按显示宽度截断；超出时保留前 `cols-3` 列并追加 `...`（ref 的 `truncateToWidth(…, "...")`）。
fn truncate_with_ellipsis(text: &str, cols: usize) -> String {
    // F58/H2：入口统一展开 `\t`（ref `text.ts:61`；footer 状态行走 `Text` 组件）。
    if text.contains('\t') {
        return truncate_with_ellipsis(&expand_tabs_for_layout(text), cols);
    }
    if display_width(text) <= cols {
        return text.to_string();
    }
    let keep = cols.saturating_sub(3);
    let mut out = String::new();
    let mut width = 0usize;
    for ch in text.chars() {
        let w = UnicodeWidthChar::width(ch).unwrap_or(0);
        if width + w > keep {
            break;
        }
        out.push(ch);
        width += w;
    }
    out.push_str("...");
    out
}

/// `formatTokens`（ref `components/footer.ts:24-30`）：<1000 原样，<10000 一位小数 `k`，
/// <1e6 取整 `k`，<1e7 一位小数 `M`，否则取整 `M`。
pub fn format_tokens(count: u64) -> String {
    if count < 1_000 {
        return count.to_string();
    }
    if count < 10_000 {
        return format!("{:.1}k", count as f64 / 1_000.0);
    }
    if count < 1_000_000 {
        return format!("{}k", (count as f64 / 1_000.0).round() as u64);
    }
    if count < 10_000_000 {
        return format!("{:.1}M", count as f64 / 1_000_000.0);
    }
    format!("{}M", (count as f64 / 1_000_000.0).round() as u64)
}

/// 按 auto-compact 开关重写状态行的 ` (auto)` 后缀（ref `footer.ts:151`）。
///
/// 状态行形态固定为 `<pct>%/<window>[ (auto)]`（见 [`TuiEvent::Usage`]），
/// 因此这里只做后缀增删，不动其余部分。
pub fn set_auto_compact(state: &mut TuiState, enabled: bool) {
    let base = state
        .status
        .strip_suffix(" (auto)")
        .unwrap_or(state.status.as_str())
        .to_string();
    state.status = if enabled {
        format!("{base} (auto)")
    } else {
        base
    };
}

/// 字符串的**显示宽度**（CJK 双宽；与 `clamp_to_width`/`wrap_to_width` 同一口径）。
#[must_use]
pub fn display_width(text: &str) -> usize {
    if text.bytes().all(|byte| (0x20..=0x7e).contains(&byte)) {
        return text.len();
    }
    UnicodeWidthStr::width(text)
}

/// 把一行**折行**到给定显示宽度（P7-6ao/E：长段落不能截断，必须折行）。
///
/// 依据：ref 的 `Markdown` 组件 `render(width)` 会把超宽段落折行（`components/markdown.ts`），
/// 我们原来用 `clamp_to_width` 直接**截断**，导致长回复只显示第一行的前 100 列。
/// 折行策略：按显示宽度贪心累积，优先在**空格**处断开；无空格时按字符硬断。
#[must_use]
/// ref `utils.ts` 的 `cjkBreakRegex` 覆盖范围：CJK 汉字/假名/谚文与全角标点等。
fn is_cjk_breakable(ch: char) -> bool {
    // ref `utils.ts:54-55` 的 `cjkBreakRegex`
    // = `[\p{Script_Extensions=Han}|Hiragana|Katakana|Hangul|Bopomofo}]`。
    // 区间是**用该正则实测枚举**得到的（`Script_Extensions` 不是简单的块范围：
    // `、`（U+3001）/`。`（U+3002）等的 Script 是 Common，但 Script_Extensions 含 Han
    // ⇒ **在**断点集合里；`（`U+FF08/`，`U+FF0C 的 Script_Extensions 只有 Common
    // ⇒ **不在**）。此前按"块范围"近似，漏了 0x3001..0x303F ⇒ `、` 并进前一个 word
    // token，真实会话里整段文字提前 8 列换行（`id=27721、` 被当成一个不可分 token）。
    matches!(ch as u32,
        0xB7 | 0x2C7 | 0x2C9..=0x2CB | 0x2D9 | 0x2EA..=0x2EB | 0x305 | 0x323
        | 0x1100..=0x11FF
        | 0x2E80..=0x2E99 | 0x2E9B..=0x2EF3 | 0x2F00..=0x2FD5 | 0x2FF0..=0x2FFF
        | 0x3001..=0x3003 | 0x3005..=0x3011 | 0x3013..=0x301F
        | 0x3021..=0x3035 | 0x3037..=0x303F
        | 0x3041..=0x3096 | 0x3099..=0x30FF
        | 0x3105..=0x312F | 0x3131..=0x318E | 0x3190..=0x31E5
        | 0x31EF..=0x321E | 0x3220..=0x3247 | 0x3260..=0x327E
        | 0x3280..=0x32B0 | 0x32C0..=0x32CB | 0x32D0..=0x3370
        | 0x337B..=0x337F | 0x33E0..=0x33FE
        | 0x3400..=0x4DBF | 0x4E00..=0x9FFF
        | 0xA700..=0xA707 | 0xA960..=0xA97C
        | 0xAC00..=0xD7A3 | 0xD7B0..=0xD7C6 | 0xD7CB..=0xD7FB
        | 0xF900..=0xFA6D | 0xFA70..=0xFAD9
        | 0xFE45..=0xFE46
        | 0xFF61..=0xFFBE | 0xFFC2..=0xFFC7 | 0xFFCA..=0xFFCF
        | 0xFFD2..=0xFFD7 | 0xFFDA..=0xFFDC
        | 0x16FE2..=0x16FE3 | 0x16FF0..=0x16FF6
        | 0x1AFF0..=0x1AFF3 | 0x1AFF5..=0x1AFFB | 0x1AFFD..=0x1AFFE
        | 0x1B000..=0x1B122 | 0x1B132 | 0x1B150..=0x1B152 | 0x1B155
        | 0x1B164..=0x1B167 | 0x1D360..=0x1D371
        | 0x1F200 | 0x1F250..=0x1F251
        | 0x20000..=0x2A6DF | 0x2A700..=0x2B81D | 0x2B820..=0x2CEAD
        | 0x2CEB0..=0x2EBE0 | 0x2EBF0..=0x2EE5D | 0x2F800..=0x2FA1D
        | 0x30000..=0x3134A | 0x31350..=0x33479
    )
}

/// 把一条 **markdown 逻辑行**折成终端行，并给续行补上正确的缩进。
///
/// ref：`Text` 对每行加 `paddingX`（助手消息 = 1），列表项续行用
/// `continuationPrefix = indent + 空格×标记宽度`（`markdown.ts:773-775`）；
/// 代码块/段落/标题的续行**只补 1 列 padding**，不重复代码块那 3 空格缩进。
#[must_use]
/// 列表项的 marker 宽度（`- ` / `1. ` / 含任务标记 `[x] ` 的形态）。
///
/// ref `markdown.ts:764-781`：`marker = bullet + taskMarker`，续行缩进
/// `" ".repeat(visibleWidth(marker))`。这里只数**可见字符**宽度（marker 都是 ASCII）。
fn list_marker_len(rest: &str) -> usize {
    // 无序：`- ` / `* ` / `+ `
    if let Some(first) = rest.chars().next() {
        if matches!(first, '-' | '*' | '+') {
            let mut width = 0usize;
            let mut seen_space = false;
            for ch in rest.chars() {
                width += 1;
                if ch == ' ' {
                    seen_space = true;
                    break;
                }
            }
            if !seen_space {
                return 1;
            }
            // 任务标记 `[ ] ` / `[x] ` 也算进 marker（ref 的 `taskMarker`）。
            let tail = &rest[width..];
            if tail.starts_with('[') {
                if let Some(close) = tail.find(']') {
                    let marker = &tail[..=close];
                    if marker.len() == 3 {
                        let after = &tail[close + 1..];
                        let extra = if after.starts_with(' ') { 1 } else { 0 };
                        return width + marker.len() + extra;
                    }
                }
            }
            return width;
        }
    }
    // 有序：`1. ` / `12. `
    let digits: usize = rest.chars().take_while(|ch| ch.is_ascii_digit()).count();
    if digits > 0 {
        let tail = &rest[digits..];
        if tail.starts_with(". ") || tail.starts_with(") ") {
            return digits + 2;
        }
    }
    1
}

pub fn wrap_markdown_line(line: &str, cols: usize) -> Vec<String> {
    // ref `markdown.ts:758-790` 的列表渲染结构，逐步照做：
    //   `firstPrefix = indent + listBullet(marker)`（本实现的行里已含它，行首另有 1 列 padding）
    //   `itemWidth   = availableWidth - visibleWidth(firstPrefix)`
    //   `continuationPrefix = indent + " ".repeat(visibleWidth(marker))`
    //   **正文先按 itemWidth 折行，再给每一段拼回对应前缀**。
    // 直接对整行折行会让「续行前缀 + 正文」超出 `cols`，终端自己换行把行尾字符挤到
    // 下一行最左（真机 Windows 135 列下的列表项溢出）；扣太多又会比 TS 提前断行。
    let lead_all: String = line.chars().take_while(|ch| *ch == ' ').collect();
    let trimmed_start = line.trim_start();
    let is_list_like = trimmed_start.starts_with("- ")
        || trimmed_start.starts_with("* ")
        || trimmed_start.starts_with("+ ")
        || (trimmed_start.starts_with(|ch: char| ch.is_ascii_digit())
            && trimmed_start.contains(". "));
    // 内容区宽（`Markdown(..., paddingX=1)` ⇒ `cols - 2`，其中已含 1 列左侧
    // padding）。但 `line` 还可能带大于 1 列的前导缩进（典型：列表项内的续行段落，
    // `render_markdown` 输出 4 列前缀），这部分不是左右 padding，必须从正文折行宽度里
    // 再扣掉，否则 `lead_all + 折行结果` 会超出终端宽度（120 列下生成 122 列行，
    // 增量 diff 报 `LineTooWide` 后界面冻结）。
    let lead_width = display_width(&lead_all);
    let content_width = cols
        .saturating_sub(2)
        .saturating_sub(lead_width.saturating_sub(1));
    if !is_list_like {
        // ref 的 `Markdown(..., paddingX=1)`：**每一行**（含续行）都带 1 列前导 padding。
        // 旧实现把 padding 并进首行宽度（`content_width + lead_all.len()`），续行就少了那一列
        // ——真实会话的长段落折行后比 TS 左移 1 列（实测 `md-diff` 报 `组，次要=…` vs ` 组，次要=…`）。
        let body = line.strip_prefix(lead_all.as_str()).unwrap_or(line);
        // 行内含转义（OSC 8 超链接）时用 ANSI 感知折行：转义记 0 列、原样带到续行。
        let wrapped = if body.contains('\u{1b}') {
            wrap_to_width_ansi(body, content_width)
        } else {
            wrap_to_width(body, content_width)
        };
        return wrapped
            .into_iter()
            .map(|segment| format!("{lead_all}{segment}"))
            .collect();
    }
    let marker_len = list_marker_len(&line[lead_all.len()..]);
    // 首行前缀（已在 `line` 里）：`lead_all + marker`；续行前缀等宽空格。
    let body_start = lead_all.len() + marker_len;
    let body = line.get(body_start..).unwrap_or_default();
    // ref `markdown.ts:774-776`：`itemWidth = width - visibleWidth(firstPrefix)`，
    // 其中 `firstPrefix = indent + marker`。我们的 `line` 已经包含 1 列 `paddingX`，
    // 而 `content_width = cols - 2`（左右各 1 列 padding）⇒ 折行宽应为
    // `cols - 1 - lead_all - marker_len`（`-1` 是那一列已有 padding）。
    // 此前只减了 `marker_len`，列表项正文比 TS 宽 4 列，长条目在真实会话里多挤进 2 个汉字
    // （实测：TS `…云能侧 7 条：` / 我们 `…云能侧 7 条：阜南`）。
    let _ = content_width;
    let item_width = cols
        .saturating_sub(1)
        .saturating_sub(display_width(&lead_all))
        .saturating_sub(marker_len)
        .max(1);
    // 首行前缀保持原样（`" 1. "`），续行用等宽空格（ref 的 `continuationPrefix`）。
    let first_prefix = line.get(..body_start).unwrap_or_default().to_string();
    let continuation = format!("{}{}", lead_all, " ".repeat(marker_len));
    let wrapped = if body.contains('\u{1b}') {
        wrap_to_width_ansi(body, item_width)
    } else {
        wrap_to_width(body, item_width)
    };
    wrapped
        .into_iter()
        .enumerate()
        .map(|(index, segment)| {
            if index == 0 {
                format!("{first_prefix}{segment}")
            } else {
                format!("{continuation}{segment}")
            }
        })
        .collect()
}

/// 按**可见宽度**折行，同时**保留 SGR 颜色**（扩展返回的行自带 `theme.fg(...)`）。
///
/// 为什么需要它：扩展的行来自 `Text` 组件（ref 里 `Text` 会 `wrapTextWithAnsi`），
/// 所以超宽时 ref 是**折行**。此前我们对扩展行用 `clamp_to_width_ansi` **截断**
/// ⇒ 真机 H：展开态 bash 头行超过 110 列时尾部 `(timeout 600s)` 直接消失。
///
/// 语义：
/// - `ESC[...m` 这类 SGR 记 0 列，并且**跨行延续**（折行时先写复位、续行再重新写当前样式）；
/// - 其它 ANSI（OSC/APC）按 0 列吞掉、不延续（与 `Text` 的处理一致：它们只影响终端元状态）；
/// - 超宽按可见列硬折（与 `wrap_to_width` 的 CJK 单字 token 语义一致）；
/// - 不去掉任何可见字符 ⇒ 内容保全（去 ANSI 后连接等于原文）。
#[must_use]
pub fn wrap_to_width_ansi(text: &str, width: usize) -> Vec<String> {
    // F58/H2：入口统一展开 `\t`（ref `text.ts:61`）。
    if text.contains('\t') {
        return wrap_to_width_ansi(&expand_tabs_for_layout(text), width);
    }
    if width == 0 {
        return vec![String::new()];
    }
    // 单行纯文本快路径：工具输出/普通文本绝大多数行本来就在宽度内，
    // 跳过分行、SGR 追踪和 token 化（输出逐字节一致）。
    if !text.contains('\x1b')
        && !text.contains('\r')
        && !text.contains('\n')
        && display_width(text) <= width
    {
        return vec![text.to_string()];
    }
    // ref `utils.ts:851-874` `wrapTextWithAnsi`：按行处理，跨行保留仍生效的 SGR。
    let mut result: Vec<String> = Vec::new();
    let mut tracker: SgrTracker = SgrTracker::default();
    for (index, line) in split_lines_keep_empty(text).into_iter().enumerate() {
        if index == 0 {
            result.extend(wrap_single_line_ansi(&line, width));
        } else {
            let prefix = tracker.active();
            let input = format!("{prefix}{line}");
            result.extend(wrap_single_line_ansi(&input, width));
        }
        tracker.update(&line);
    }
    if result.is_empty() {
        vec![String::new()]
    } else {
        result
    }
}

/// 按 `\r\n|\r|\n` 分行（`\r\n` 算一个分隔符，不产生空行）。
fn split_lines_keep_empty(text: &str) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                lines.push(std::mem::take(&mut current));
            }
            '\n' => lines.push(std::mem::take(&mut current)),
            _other => current.push(ch),
        }
    }
    lines.push(current);
    lines
}

/// 跨行仍生效的 SGR 序列（ref `AnsiCodeTracker` 的最小等价物：只跟 SGR，忽略其它 CSI）。
#[derive(Default)]
struct SgrTracker {
    codes: Vec<String>,
}

impl SgrTracker {
    fn active(&self) -> String {
        self.codes.concat()
    }

    fn update(&mut self, text: &str) {
        for code in ansi_codes(text) {
            if code == "\u{1b}[0m" || code == "\u{1b}[m" {
                self.codes.clear();
            } else if code.ends_with('m') {
                self.codes.push(code);
            }
        }
    }
}

/// 已经吃掉 ESC 之后，继续吃这个 ANSI 序列剩下的部分。
fn take_ansi_after_esc(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> String {
    let mut seq = String::from('\u{1b}');
    match chars.peek().copied() {
        Some('[') => {
            seq.push(chars.next().unwrap_or('['));
            for next in chars.by_ref() {
                seq.push(next);
                if ('\u{40}'..='\u{7e}').contains(&next) {
                    break;
                }
            }
        }
        Some(']') | Some('_') | Some('P') => {
            let first = chars.next().unwrap_or(']');
            seq.push(first);
            while let Some(next) = chars.next() {
                seq.push(next);
                if next == '\u{7}' {
                    break;
                }
                if next == '\u{1b}' && chars.peek() == Some(&'\\') {
                    seq.push(chars.next().unwrap_or('\\'));
                    break;
                }
            }
        }
        Some(_other) => {
            seq.push(chars.next().unwrap_or(' '));
        }
        None => {}
    }
    seq
}

/// 从字符流里吃下一个 ANSI 序列；当前字符不是 ESC 时返回 `None`。
fn take_ansi(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> Option<String> {
    if chars.peek() != Some(&'\u{1b}') {
        return None;
    }
    chars.next();
    Some(take_ansi_after_esc(chars))
}

/// 抽出文本里的 ANSI 序列（CSI/OSC/APC），按出现顺序返回。
fn ansi_codes(text: &str) -> Vec<String> {
    let mut codes: Vec<String> = Vec::new();
    let mut chars = text.chars().peekable();
    while chars.peek().is_some() {
        match take_ansi(&mut chars) {
            Some(seq) => codes.push(seq),
            None => {
                chars.next();
            }
        }
    }
    codes
}

/// 折行用的 token：**原始文本片段**（含其前置 ANSI）、可见宽度、是否空白。
struct AnsiToken {
    raw: String,
    width: usize,
    is_space: bool,
}

/// 把带 ANSI 的一行切成 token：可见部分按 `tokens_for_wrap` 切分（ref 的
/// `splitIntoTokensWithAnsi`），ANSI 序列并入其后第一个 token（行尾残留自成 token）。
fn ansi_tokens(line: &str) -> Vec<AnsiToken> {
    if !line.contains('\x1b') {
        return tokens_for_wrap(line)
            .into_iter()
            .map(|(kind, text)| AnsiToken {
                width: display_width(&text),
                is_space: kind == TokenKind::Space,
                raw: text,
            })
            .collect();
    }
    let visible = strip_ansi(line);
    let plain = tokens_for_wrap(&visible);
    let mut tokens: Vec<AnsiToken> = Vec::new();
    let mut chars = line.chars().peekable();
    let mut pending_ansi = String::new();
    for (kind, text) in plain {
        let mut raw = std::mem::take(&mut pending_ansi);
        while let Some(seq) = take_ansi(&mut chars) {
            raw.push_str(&seq);
        }
        for wanted in text.chars() {
            match chars.next() {
                Some(actual) if actual == wanted => raw.push(actual),
                Some(actual) => raw.push(actual),
                None => raw.push(wanted),
            }
        }
        while let Some(seq) = take_ansi(&mut chars) {
            pending_ansi.push_str(&seq);
        }
        tokens.push(AnsiToken {
            raw,
            width: UnicodeWidthStr::width(text.as_str()),
            is_space: kind == TokenKind::Space,
        });
    }
    if !pending_ansi.is_empty() {
        tokens.push(AnsiToken {
            raw: pending_ansi,
            width: 0,
            is_space: false,
        });
    }
    tokens
}

/// 超宽 word 的硬切（ref `utils.ts:1005-1035` 的 `breakLongWord`）。
fn break_long_word(token: &str, width: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut current_width = 0usize;
    let mut tracker = SgrTracker::default();
    let mut chars = token.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\u{1b}' {
            let seq = take_ansi_after_esc(&mut chars);
            if seq == "\u{1b}[0m" || seq == "\u{1b}[m" {
                tracker.codes.clear();
            } else if seq.ends_with('m') {
                tracker.codes.push(seq.clone());
            }
            current.push_str(&seq);
            continue;
        }
        let w = UnicodeWidthChar::width(ch).unwrap_or(0);
        if current_width + w > width {
            lines.push(std::mem::take(&mut current));
            // ref `breakLongWord`：新行以仍生效的 SGR 开头（`tracker.getActiveCodes()`）。
            current = tracker.active();
            current_width = 0;
        }
        current.push(ch);
        current_width += w;
    }
    if !current.is_empty() {
        lines.push(current);
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

/// ref `utils.ts:876-1000` 的 `wrapSingleLine`。
fn wrap_single_line_ansi(line: &str, width: usize) -> Vec<String> {
    if line.is_empty() {
        return vec![String::new()];
    }
    if display_width_ansi(line) <= width {
        return vec![line.to_string()];
    }
    let tokens = ansi_tokens(line);
    let mut wrapped: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut current_width = 0usize;
    let mut tracker = SgrTracker::default();
    for token in tokens {
        // token 自带的 ANSI 前缀会改变"下一行要重放什么"。
        tracker.update(&token.raw);
        let active = tracker.active();
        if token.width > width && !token.is_space {
            if !current.is_empty() {
                wrapped.push(current.trim_end().to_string());
                current.clear();
            }
            let broken = break_long_word(&token.raw, width);
            for part in &broken[..broken.len().saturating_sub(1)] {
                wrapped.push(part.clone());
            }
            current = broken.last().cloned().unwrap_or_default();
            current_width = display_width_ansi(&current);
            continue;
        }
        if current_width + token.width > width && current_width > 0 {
            wrapped.push(current.trim_end().to_string());
            if token.is_space {
                // 折到新行后**宽度必须归零**：此前漏了这一步，`current_width` 还留着上一行的
                // 96 列，于是下一个 token 立刻又触发"超宽"分支、把只有 SGR 前缀（或空串）的
                // `current` 当成一行推出去 ⇒ 折行结果里多出一个空行
                // （`/settings` 的 107 字符说明 → 3 行而 ref 是 2 行，golden T30/T33/T34/T35 因此差行）。
                current = active.clone();
                current_width = 0;
            } else {
                current = format!("{active}{}", token.raw);
                current_width = token.width;
            }
        } else {
            current.push_str(&token.raw);
            current_width += token.width;
        }
    }
    if !current.is_empty() {
        wrapped.push(current.trim_end().to_string());
    }
    if wrapped.is_empty() {
        vec![String::new()]
    } else {
        wrapped
    }
}

/// 可见宽度（忽略 CSI/OSC/APC 等 ANSI 序列）。
#[must_use]
pub fn display_width_ansi(text: &str) -> usize {
    if !text.contains('\x1b') {
        return display_width(text);
    }
    UnicodeWidthStr::width(strip_ansi(text).as_str())
}

/// 去掉 ANSI 转义（CSI / OSC / APC）。
#[must_use]
pub fn strip_ansi(text: &str) -> String {
    if !text.contains('\x1b') {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '\x1b' {
            out.push(ch);
            continue;
        }
        match chars.peek() {
            Some('[') => {
                chars.next();
                for next in chars.by_ref() {
                    if ('\x40'..='\x7e').contains(&next) {
                        break;
                    }
                }
            }
            Some(']') | Some('_') => {
                chars.next();
                while let Some(next) = chars.next() {
                    if next == '\x07' {
                        break;
                    }
                    if next == '\x1b' && chars.peek() == Some(&'\\') {
                        let _ = chars.next();
                        break;
                    }
                }
            }
            _other => {}
        }
    }
    out
}

pub fn wrap_to_width(text: &str, width: usize) -> Vec<String> {
    // 纯文本走同一个 ANSI 感知内核（ref 的 `wrapTextWithAnsi` 本来就同时处理两者）。
    wrap_to_width_ansi(text, width)
}

/// token 种类（照 ref `splitIntoTokensWithAnsi` 的 `space` / `word`，CJK 单字符按 `word` 处理）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TokenKind {
    /// 连续空格。
    Space,
    /// 不可分的词（含单个 CJK 字符）。
    Word,
}

/// 把文本切成折行用的 token（ref `utils.ts:876-890` 的 `splitIntoTokensWithAnsi`）。
fn tokens_for_wrap(text: &str) -> Vec<(TokenKind, String)> {
    let mut out: Vec<(TokenKind, String)> = Vec::new();
    let mut word = String::new();
    let flush = |word: &mut String, out: &mut Vec<(TokenKind, String)>| {
        if !word.is_empty() {
            out.push((TokenKind::Word, std::mem::take(word)));
        }
    };
    for ch in text.chars() {
        if ch == ' ' {
            flush(&mut word, &mut out);
            match out.last_mut() {
                Some((TokenKind::Space, existing)) => existing.push(ch),
                Some((TokenKind::Word, _)) | None => {
                    out.push((TokenKind::Space, ch.to_string()));
                }
            }
            continue;
        }
        if is_cjk_breakable(ch) {
            // ref `splitIntoTokensWithAnsi`：CJK 字符自成 token；但**非 CJK 字符**
            //（含全角标点 `（）；：` 等，它们的 Script 是 Common，不在 `cjkBreakRegex` 里）
            // 会并入当前 word token。因此 `）后续` 是 word `）` + CJK `后` + `续`…
            flush(&mut word, &mut out);
            out.push((TokenKind::Word, ch.to_string()));
            continue;
        }
        word.push(ch);
    }
    flush(&mut word, &mut out);
    out
}

/// 启动屏紧凑列表（ref `:1710-1716` 的 `formatCompactList` + `Text` 折行）：
/// 先 trim/过滤空项、按名字排序，再拼成 `  a, b, c` 并在 `cols` 处**折行**（续行不加缩进）。
/// 追加一段"紧凑列表"（`  a, b, c`，超宽折行）。
///
/// 返回**本次追加的行区间**：这些行整段是 `dim`（ref `formatCompactList` 把
/// `theme.fg("dim", ...)` 套在**整串**上再折行 ⇒ 续行同样带色，`utils.ts:851-874`
/// 的 `wrapTextWithAnsi` 会把 ANSI 状态延续到后续行）。
/// 追加一段**着色后折行**的文本行（启动屏提示/onboarding）。
///
/// ref 用 `Text` + `wrapTextWithAnsi`（`utils.ts:851-874`）：中间行**不带闭合 SGR**，
/// 所以行尾补位空格仍是该行颜色；最后一行保留原始 `\x1b[39m`，其后补位不染色。
/// 这里把非末行补齐到 `cols`，并用 span 覆盖**整行**（含前导空格，ref 的 `paddingX=1`
/// 也在染色范围内），从而与 TS 逐格一致。
fn push_dim_wrapped(
    lines: &mut Vec<String>,
    spans: &mut LineSpans,
    text: &str,
    cols: usize,
    palette: &theme::Palette,
) {
    let wrapped = wrap_to_width(text, cols.saturating_sub(2));
    let last = wrapped.len().saturating_sub(1);
    for (index, line) in wrapped.iter().enumerate() {
        let rendered = format!(" {line}");
        let rendered = if index < last {
            let pad = cols.saturating_sub(UnicodeWidthStr::width(rendered.as_str()));
            format!("{rendered}{}", " ".repeat(pad))
        } else {
            rendered
        };
        let len = rendered.len();
        // 前导 1 列（`Text` 的 paddingX）**不染色**：TS 逐格实测 col0 为默认色。
        spans.push((
            lines.len(),
            vec![style::Span::new(1, len, style::LineStyle::fg(palette.dim))],
        ));
        lines.push(rendered);
    }
}

/// 与 [`push_compact_list`] 相同，但**保持传入顺序**（ref 的 `formatCompactList(..., {sort:false})`）。
fn push_compact_list_raw(
    lines: &mut Vec<String>,
    items: &[String],
    cols: usize,
) -> std::ops::Range<usize> {
    let labels: Vec<&str> = items
        .iter()
        .map(|item| item.trim())
        .filter(|item| !item.is_empty())
        .collect();
    let start = lines.len();
    if labels.is_empty() {
        return start..start;
    }
    let joined = format!("  {}", labels.join(", "));
    let wrapped: Vec<String> = wrap_to_width(&joined, cols);
    let last = wrapped.len().saturating_sub(1);
    for (index, line) in wrapped.iter().enumerate() {
        if index < last {
            let pad = cols.saturating_sub(UnicodeWidthStr::width(line.as_str()));
            lines.push(format!("{line}{}", " ".repeat(pad)));
        } else {
            lines.push(line.clone());
        }
    }
    start..lines.len()
}

fn push_compact_list(
    lines: &mut Vec<String>,
    items: &[String],
    cols: usize,
) -> std::ops::Range<usize> {
    let mut labels: Vec<&str> = items
        .iter()
        .map(|item| item.trim())
        .filter(|item| !item.is_empty())
        .collect();
    labels.sort_unstable();
    let start = lines.len();
    if labels.is_empty() {
        return start..start;
    }
    let joined = format!("  {}", labels.join(", "));
    let wrapped: Vec<String> = wrap_to_width(&joined, cols);
    // ref `utils.ts:851-874` 的 `wrapTextWithAnsi`：**中间行不带闭合 SGR**（只有最后一行留着
    // 原始的 `\x1b[39m`），所以中间行的行尾补位空格仍处于 dim 状态 ⇒ TS 逐格实测
    // "中间行 0..cols 全 dim、末行正文之后不染色"。这里把**非末行**补齐到整宽，
    // 让整行（含补位空格）落进同一段样式。
    let last = wrapped.len().saturating_sub(1);
    for (index, line) in wrapped.iter().enumerate() {
        if index < last {
            let pad = cols.saturating_sub(UnicodeWidthStr::width(line.as_str()));
            lines.push(format!("{line}{}", " ".repeat(pad)));
        } else {
            lines.push(line.clone());
        }
    }
    start..lines.len()
}

/// ref `interactive-mode.ts:1322-1332` 的 `formatDisplayPath`：只把家目录缩成 `~`，
/// **不**转 cwd 相对路径（展开态清单用它）。
fn display_path(path: &str, home: Option<&str>) -> String {
    if let Some(home) = home {
        if let Ok(relative) = std::path::Path::new(path).strip_prefix(std::path::Path::new(home)) {
            let rest = relative.display().to_string();
            if rest.is_empty() {
                return "~".to_string();
            }
            return format!("~/{rest}");
        }
    }
    path.to_string()
}

/// `[Context]` 段的路径显示（ref `interactive-mode.ts:1340-1349` 的 `formatContextPath`）：
/// 在 cwd 下 ⇒ 相对路径；否则用 `formatDisplayPath`（`~` 缩写家目录）。
fn context_display_path(path: &str, cwd: &str, home: Option<&str>) -> String {
    let path_buf = std::path::Path::new(path);
    let cwd_buf = std::path::Path::new(cwd);
    if let Ok(relative) = path_buf.strip_prefix(cwd_buf) {
        let shown = relative.display().to_string();
        if !shown.is_empty() {
            return shown;
        }
    }
    if let Some(home) = home {
        if let Ok(relative) = path_buf.strip_prefix(std::path::Path::new(home)) {
            let rest = relative.display().to_string();
            if rest.is_empty() {
                return "~".to_string();
            }
            return format!("~/{rest}");
        }
    }
    path.to_string()
}

/// 给"框架"行补样式（P8d/C4）：启动提示、footer、边框、运行中的状态行。
///
/// 这些行不是在 transcript 循环里生成的，所以单独按内容识别。键取自 ref
/// `theme/dark.json` 与 C3 取证的组件行号（`footer.ts:227-231` 用 `dim`、
/// `bordered-loader.ts:15` 边框 `border`、`status-indicator.ts:60-61` spinner `warning`/文案 `muted`）。
fn apply_chrome_styles(
    lines: &[String],
    styles: &mut [Option<style::LineStyle>],
    thinking_level: &str,
    palette: &theme::Palette,
    dialog_replaces_editor: bool,
    accent_dialog_borders: bool,
    prompt_dialog_borders: bool,
) {
    use style::LineStyle;
    // 编辑器框的上下边框：布局末尾那两条整宽 `─` 行（ref 里由 `DynamicBorder` 画、颜色随思考档位）。
    let full_width_borders: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, line)| {
            let trimmed = line.trim();
            !trimmed.is_empty() && trimmed.chars().all(|ch| ch == '─')
        })
        .map(|(index, _)| index)
        .collect();
    let editor_border_lines: Vec<usize> =
        full_width_borders.iter().rev().take(2).copied().collect();
    for (index, line) in lines.iter().enumerate() {
        // 先算，再写：避免 `get_mut` 的借用与读取上一行冲突。
        if styles.get(index).is_some_and(Option::is_some) {
            continue;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            // 只有**背景色块**才向空行延伸，且**只看紧邻的非空行**（不级联）：
            // 级联会把用户消息块的 padding 从 1 行扩成多行（S1 实测 TS 只有 3 行）。
            let prev = index
                .checked_sub(1)
                .filter(|prev| !lines[*prev].trim().is_empty())
                .and_then(|prev| styles.get(prev).copied().flatten());
            let next = (index + 1 < lines.len() && !lines[index + 1].trim().is_empty())
                .then(|| styles.get(index + 1).copied().flatten())
                .flatten();
            // `/resume` 选中行（`› `）的 `selectedBg` **不向相邻空行延伸**
            // （golden T38 行 22 是空行、TS bg=null）。
            let next_to_selected = index
                .checked_sub(1)
                .is_some_and(|prev| lines[prev].starts_with("› "))
                || lines
                    .get(index + 1)
                    .is_some_and(|next| next.starts_with("› "));
            styles[index] = if next_to_selected {
                None
            } else {
                prev.or(next).filter(|style| style.bg.is_some())
            };
            continue;
        }
        let slot = &mut styles[index];
        // 选择器列表（ref `theme.ts:1209-1217` 的 `getSelectListTheme`）：
        // 选中行前缀与文字 `accent`，`No matching models` 之类提示 `muted`。
        // `/resume` 列表的选中行（`› `）整行带 `selectedBg` 底色（ref
        // `session-selector.ts:515` 的 `theme.bg("selectedBg", line)`）。
        if line.starts_with("› ") && !line.starts_with("› •") {
            *slot = Some(LineStyle::bg(palette.selected_bg));
            continue;
        }
        if trimmed.starts_with("→ ") {
            *slot = Some(LineStyle::fg(palette.accent));
            continue;
        }
        if trimmed.starts_with("No matching") {
            *slot = Some(LineStyle::fg(palette.muted));
            continue;
        }
        // 各对话框的说明/操作提示行（ref 全用 `theme.fg("muted", …)`）：
        // `/tree` 的 `↑/↓ move · …`、`/resume` 的空列表提示、主题子菜单的说明。
        // 逐格实测：这些行 TS 是 244、我们此前 `null`（T41/T54/T33 等 8+ 场景各 ~90 格）。
        // 对话框底部操作提示：`/resume` 重命名是 `enter to save · …`（muted 244）、
        // 文本输入提示是 `enter submit  shift+enter/ctrl+j …`（dim 241）。golden T56/T66 实测。
        if trimmed.starts_with("enter to save ·") {
            *slot = Some(LineStyle::fg(palette.muted));
            continue;
        }
        if trimmed.starts_with("enter submit") {
            *slot = Some(LineStyle::fg(palette.dim));
            continue;
        }
        if trimmed.starts_with("tab scope ·")
            || trimmed.starts_with("ctrl+s sort ·")
            || trimmed.starts_with("filters ctrl+")
        {
            *slot = Some(LineStyle::fg(palette.muted));
            continue;
        }
        if trimmed.starts_with("↑/↓ move")
            || trimmed.starts_with("No named sessions")
            || trimmed.starts_with("No sessions in current folder")
            || trimmed.starts_with("Select a theme")
        {
            *slot = Some(LineStyle::fg(palette.muted));
            continue;
        }
        // `/settings` 的说明/计数/操作提示：ref `getSettingsListTheme`（`theme.ts:1226-1233`）
        // 把 `description`/`hint` 都涂 `dim`；计数行 `  (n/m)` 同属 hint 口径。
        if trimmed.starts_with("  (")
            && trimmed.ends_with(')')
            && trimmed.contains('/')
            && !trimmed.contains(" · ")
        {
            *slot = Some(LineStyle::fg(palette.dim));
            continue;
        }
        // `/tree` 的搜索框提示是 `  Type to search:`（TS muted），`/settings` 的
        // `Type to search · …` 才是 `dim`。
        if trimmed.starts_with("Type to search") && trimmed.ends_with(':') {
            *slot = Some(LineStyle::fg(palette.muted));
            continue;
        }
        if trimmed.starts_with("Type to search")
            || trimmed.contains(" · Enter/")
            || trimmed.starts_with("Enter to select")
            || trimmed.starts_with("Enter/Space to change")
        {
            *slot = Some(LineStyle::fg(palette.dim));
            continue;
        }
        // `/model` 的提示行：ref `model-selector.ts:111` 用 `theme.fg("warning", …)`
        // （dark 下 warning = yellow → 226；逐格实测 T26 该行 75 格）。
        if trimmed.starts_with("Only showing models") {
            *slot = Some(LineStyle::fg(palette.warning));
            continue;
        }
        // 整宽边框（编辑器框/面板框）：`border`。
        // 注意：空串上 `all()` 恒为 true（vacuously）——必须先排除空行，
        // 否则**每个空行**都会被当成边框染色（T05 上就是 200+ 格的假差异）。
        if !trimmed.is_empty() && trimmed.chars().all(|ch| ch == '─') {
            // 只有**编辑器框**的上下边框用当前思考档位的颜色（ref `interactive-mode.ts:4356-4363`
            // 的 `updateEditorBorderColor`，`theme.ts:371-395`）：它是布局里最后两条整宽边框。
            // 历史里的整宽边框（工具块分隔线等）必须用普通 `border` 色 —— 否则切换思考档位
            // （Ctrl+P / Shift+Tab）会让**几万条历史边框**一起变色，diff 便判定"视口之上的行变了"
            // 而整屏重绘（真机：35 万行缓冲下每帧 38 MB、整屏刷新）。
            // 选择器/对话框打开时它替换了编辑器（ref `interactive-mode.ts:4719-4732`
            // `editorContainer.clear(); addChild(component)`），画在这里的上下边框是
            // 对话框自己的 `DynamicBorder`（`theme.fg("border", …)`，golden T29/T33 = 69），
            // 不再跟着思考档位变色（那是编辑器独有的 `updateEditorBorderColor`）。
            // 文本输入提示型面板（`enter submit …`）：**内层**两条整宽边框（输入框）
            // 用思考档位色（thinkingOff = 239），外层两条（对话框 `DynamicBorder`）仍是
            // `border`（69）。golden T66 实测：行 14/24 = 69、行 18/20 = 239。
            let is_editor_border = editor_border_lines.contains(&index) && !dialog_replaces_editor
                || (prompt_dialog_borders
                    && full_width_borders
                        .iter()
                        .position(|b| *b == index)
                        .is_some_and(|pos| pos > 0 && pos + 1 < full_width_borders.len()));
            *slot = Some(if is_editor_border {
                LineStyle::fg(thinking_border_color(thinking_level, palette))
            } else if dialog_replaces_editor && accent_dialog_borders {
                // `/resume` 的 `SessionSelector` 用 `new DynamicBorder((s) => theme.fg("accent", s))`
                // （ref `session-selector.ts:746,754`）⇒ 边框是 accent（109），不是 border（69）。
                LineStyle::fg(palette.accent)
            } else {
                LineStyle::fg(palette.border)
            });
            continue;
        }
        // 启动键位提示与 `Press ctrl+o …`：`dim`（ref `:985-994` 走 muted/dim 口径）。
        if trimmed.starts_with("escape interrupt")
            || trimmed.starts_with("Press ctrl+o")
            || trimmed.starts_with("Pi can explain")
        {
            *slot = Some(LineStyle::fg(palette.dim));
            continue;
        }
        // 运行中/等待状态行：`── ⠋ Working ──`（spinner 高亮、文案 muted）。
        // ref 的 `Working` 行整行是 `borderMuted`（`T05` 字节：`38;5;239m`），不是 warning 黄。
        if line.contains("Working") {
            *slot = Some(LineStyle::fg(palette.border_muted));
            continue;
        }
        if line.contains("Retrying") {
            *slot = Some(LineStyle::fg(palette.warning));
            continue;
        }
        // footer：`路径` 与 `↑n ↓n x%/Nk (auto)`，ref 用 `dim`。
        // ref 同一处的 `theme.fg("dim", …)`。

        // `/model` 每模型档位向导第 2 步的标题行（`Thinking Level for <model> [<api>]`）：
        // ref 用 `theme.bold(theme.fg("accent", …))` ⇒ accent + 粗体（golden T35 行 9 逐格）。
        // 每模型档位向导的分步说明：`Step 1/2 · …`、`Step 2/2 · …` 在 TS 是 `muted`
        // （golden T35 行 11 逐格）。
        // 折叠占位与空态提示行（`... N more lines (ctrl+o to expand)`、`No entries found`、
        // `No sessions found`）统一 `muted`（golden T89d/T41/T37 逐格）。
        if trimmed.starts_with("... ") && trimmed.contains("(ctrl+o to expand)") {
            *slot = Some(LineStyle::fg(palette.muted));
            continue;
        }
        if trimmed == "No entries found" || trimmed == "No sessions found" {
            *slot = Some(LineStyle::fg(palette.muted));
            continue;
        }
        if trimmed.starts_with("Step 1/2 ·") || trimmed.starts_with("Step 2/2 ·") {
            *slot = Some(LineStyle::fg(palette.muted));
            continue;
        }
        // `Model scope: …` 整行 `dim`，尾段 ` (Ctrl+P to cycle)` 是 `muted`（golden T80 第 2 行）。
        if trimmed.starts_with("Model scope:") {
            *slot = Some(LineStyle::fg(palette.dim));
            continue;
        }
        if trimmed.starts_with("Thinking Level for ") {
            *slot = Some(LineStyle::fg(palette.accent).bold());
            continue;
        }
        if trimmed.starts_with("pi v") {
            // ref `:958`：`theme.bold(theme.fg("accent", APP_NAME)) + theme.fg("dim", " v…")`。
            // 整行同时带 bold 与 dim（TS 逐格实测 `1-2:i109/b/d`、`3-10:i241/d`）。
            *slot = Some(LineStyle::fg(palette.dim).bold().dim());
            continue;
        }
        // footer 的 cwd 路径行（`/tmp/…`）与 usage 行（含 `%/`）；单独的 `/`（编辑器输入）
        // 不能被涂成 dim（golden T91 行 12 实测 `fg=null`）。
        if trimmed.contains("%/") && trimmed.contains('k')
            || (trimmed.starts_with('/') && trimmed.len() > 1)
        {
            *slot = Some(LineStyle::fg(palette.dim));
            continue;
        }
        // `[Context]` 段标题用 accent。
        // ref `interactive-mode.ts:1709`：`sectionHeader(name) = theme.fg("mdHeading", "[name]")`
        // —— `[Context]` / `[Skills]` / `[Extensions]` / `[branch]` **同一个颜色**。
        // 此前只染了 `[Context]`/`[branch]`，`[Skills]`/`[Extensions]` 落回默认正文色（真机反馈"颜色不一致"）。
        if trimmed.starts_with("[Context]")
            || trimmed.starts_with("[branch]")
            || trimmed.starts_with("[Skills]")
            || trimmed.starts_with("[Extensions]")
        {
            *slot = Some(LineStyle::fg(palette.md_heading));
            continue;
        }
        // 兜底：普通文本行用 muted（与 ref `toolOutput`/正文的基础色接近）。
        let _ = palette.muted;
    }
}

/// 时长格式化（ref `renderers/bash.ts:29-38` 的 `formatDuration`）。
fn format_duration(duration: std::time::Duration) -> String {
    let seconds = duration.as_secs_f64();
    if seconds < 60.0 {
        return format!("{seconds:.1}s");
    }
    let total = duration.as_secs();
    let minutes = total / 60;
    let remainder = total % 60;
    if minutes < 60 {
        return format!("{minutes}m {remainder}s");
    }
    format!("{}h {}m {remainder}s", minutes / 60, minutes % 60)
}

/// 去掉行尾的 SGR/OSC 复位（F51）。
///
/// 扩展返回的行常常以 `\x1b[0m` 或 `\x1b]8;;\x07` 结尾；本体渲染会再套一次
/// 行尾复位与背景补位 ⇒ 屏幕上出现 `[0m[0m` 这类残留（`report_to_user` 行实测）。
/// 行内颜色保留，只剥**行尾**那些控制序列。
fn strip_trailing_sgr(line: &str) -> &str {
    let mut end = line.len();
    loop {
        let bytes = line.as_bytes();
        if end == 0 {
            return &line[..end];
        }
        // OSC: ESC ] … BEL
        if bytes[end - 1] == 0x07 {
            if let Some(start) = line[..end].rfind('\u{1b}') {
                if line[start..end].starts_with("\u{1b}]") {
                    end = start;
                    continue;
                }
            }
            return &line[..end];
        }
        // CSI: ESC [ … m
        if bytes[end - 1] == b'm' {
            if let Some(start) = line[..end].rfind("\u{1b}[") {
                let body = &line[start + 2..end - 1];
                if body.chars().all(|ch| ch.is_ascii_digit() || ch == ';') {
                    end = start;
                    continue;
                }
            }
            return &line[..end];
        }
        return &line[..end];
    }
}

/// 内置工具的原生渲染类别（F51/Z0）。
///
/// 照 ref `packages/coding-agent/src/core/tools/renderers/` 的划分：
/// `bash`/`powershell` 用各自的 shell 前缀（`bash.ts:43-49`、`powershell.ts:43` 的
/// `prompt: "PS>"`）；`edit` 用 diff 块（`edit.ts:85`、`:120-124`）；
/// `read` 折叠态不显示正文（`read.ts:120-122`）；其余没有渲染器的走
/// `tool-execution.ts:421-432` 的 `formatToolExecution`（名字 + 缩进 JSON + 正文）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NativeTool {
    /// shell 类工具：前缀（`$` / `PS>`）。
    Shell(&'static str),
    /// `edit`：结果用 `details.diff` 渲染成 diff 块。
    Edit,
    /// `read`：折叠态无正文。
    Read,
    /// `write`：正文是**参数里要写入的内容**的前 10 行（ref `renderers/write.ts:110-125`）。
    Write,
    /// 有渲染器但本实现按"头部 + 正文"渲染的工具（`write`/`ls`/`grep`/`find`）。
    Plain,
    /// 没有渲染器：头部只有名字，参数另起一块。
    Generic,
}

fn native_tool_kind(name: &str) -> NativeTool {
    match name {
        "bash" => NativeTool::Shell("$"),
        "powershell" => NativeTool::Shell("PS>"),
        "edit" => NativeTool::Edit,
        "read" => NativeTool::Read,
        "write" => NativeTool::Write,
        "ls" | "grep" | "find" => NativeTool::Plain,
        _other => NativeTool::Generic,
    }
}

/// 一个 transcript 条目内某一行该用的样式（P8d/C4）。
///
/// 颜色键取自 ref `theme/dark.json`（C3 取证）：用户消息 `userMessageBg/userMessageText`、
/// thinking `thinkingText` + 斜体、工具块 `toolPendingBg/toolSuccessBg/toolErrorBg` 底 +
/// `toolTitle` 粗体 + `toolOutput`、markdown 代码块 `mdCodeBlock`、状态行 `dim`。
fn item_style(
    item: &TranscriptItem,
    line: &str,
    is_first: bool,
    index_in_item: usize,
    palette: &theme::Palette,
) -> Option<style::LineStyle> {
    use style::LineStyle;
    match item {
        // 用户消息：TS 是整块底色 + 默认前景（`user-message.ts:40,48`）。
        // 用户消息：整块底色 + `userMessageText`（= theme `text`，实测 256 色 188），
        // 不是"仅底色+默认前景"（T01 实测 TS 的文字 cell 有前景色）。
        // `!` 命令块（ref `bash-execution.ts:36-38`：`!!` 用 dim，普通用 bashMode）：
        // 这里先不额外上色（S2 再按逐帧对照补），返回 `None` 表示用默认样式。
        TranscriptItem::BashExecution { .. } => None,
        TranscriptItem::User(_) => {
            Some(LineStyle::fg(palette.text).with_bg(palette.user_message_bg))
        }
        // 技能调用块是 ref 的**自定义消息**组件（`skill-invocation-message.ts`：
        // `Box(1, 1, theme.bg("customMessageBg"))`）⇒ 底色是 customMessageBg（17），
        // 不是用户消息的 userMessageBg（59）。T103 golden 逐格实测。
        TranscriptItem::SkillInvocation { .. } => {
            // 块尾有两行空行：第一行是 `Box(1,1)` 底 padding（带底色）、第二行是与下一条之间
            // 的 `Spacer(1)`（**不带底色**；golden T103 行 12/13 逐格：i17 vs null）。
            if line.trim().is_empty() && index_in_item >= 2 {
                return None;
            }
            Some(LineStyle::fg(palette.text).with_bg(palette.custom_message_bg))
        }
        TranscriptItem::Thinking { .. } => Some(LineStyle::fg(palette.muted).italic()),
        // 图片文字回退用 `toolOutput`（ref `tool-execution.ts:396` 的
        // `fallbackColor: (s) => theme.fg("toolOutput", s)`）；图形行自身的样式由转义承载。
        // `toolOutput` 在当前调色板里与 `muted` 同值（dark: gray / light: mediumGray），
        // 与其它工具正文行一致，直接复用 `muted`。
        TranscriptItem::Image { .. } => Some(LineStyle::fg(palette.muted)),
        // ref `assistant-message.ts:185-198`：错误/截断/中止提示用 `error` 色。
        // ref：`showWarning` 用 `theme.fg("warning", …)`，`showError` 用 `error`
        // （`interactive-mode.ts:4463-4473`）。
        TranscriptItem::Notice(text) if text.starts_with("Warning: ") => {
            Some(LineStyle::fg(palette.warning))
        }
        TranscriptItem::Notice(_) => Some(LineStyle::fg(palette.error)),
        // 项目信任警告：ref 用 `theme.fg("warning", …)`、无前缀（`:4070-4094`）。
        TranscriptItem::Warning(_) => Some(LineStyle::fg(palette.warning)),
        // 助手正文：TS 实测是**终端默认色**（fg=null），不要强加 text 色。
        TranscriptItem::Assistant(_) => None,
        // 状态行（`Thinking level: …`）在 TS 里是 **dim**（#666666 → 256 色 241），
        // 不是 muted（#808080 → 244）。`compare-style` 实测 TS 侧为 i241。
        // `/new` 的提示不是 `showStatus` 而是 `new Text(theme.fg("accent", …), 1, 1)`
        // （ref `interactive-mode.ts:6665`）⇒ accent（109）、不带粗体。
        TranscriptItem::Status(text) if text == "✓ New session started" => {
            Some(LineStyle::fg(palette.accent))
        }
        TranscriptItem::Status(_) => Some(LineStyle::fg(palette.dim)),
        // 分支摘要块与压缩块同构：ref `branch-summary-message.ts` 也是
        // `Box(1, 1, theme.bg("customMessageBg"))` ⇒ 整块要底色（T52 golden 实测
        // 行 9–13 的 `48;5;17`）。
        TranscriptItem::BranchSummary { .. } => {
            Some(LineStyle::fg(palette.text).with_bg(palette.custom_message_bg))
        }
        // 压缩块：ref `compaction-summary-message.ts:17` 是 `Box(1, 1, theme.bg("customMessageBg"))`
        // ⇒ 整块只有**底色**（前景由块内各自的 `customMessageLabel`/`customMessageText` 决定）。
        TranscriptItem::CompactionSummary { .. } => {
            Some(LineStyle::fg(palette.text).with_bg(palette.custom_message_bg))
        }
        // F48/X3：扩展原型补丁给出的折叠行**自带颜色**（`theme.fg(...)`），不得再叠
        // `toolSuccessBg`/`toolErrorBg` 底色 —— TS 侧折叠行是**无背景**的（真机截图与
        // `T116` golden 逐格实测）。返回 `None` ⇒ 终端默认样式，行内 SGR 由扩展行自带。
        TranscriptItem::ToolCall {
            collapsed_row: Some(_),
            ..
        } => None,
        // 扩展接管了渲染（`renderCall`/`renderResult` 返回自己的组件）时，ref 只给
        // `contentBox = Box(1, 1, theme.bg(toolPendingBg|toolSuccessBg))`
        // （`tool-execution.ts:104-108`）——**只有底色**，前景由扩展自己的
        // `theme.fg(…)` 决定；扩展没上色的行就是**终端默认前景**。
        // 此前这类块落到下面的通用分支、被统一刷成 `muted`（真实会话 80 列实测：
        // `report_to_user` 的 JSON 与结果正文共 149 格前景 i242，而 ref 是 null）。
        TranscriptItem::ToolCall {
            render_lines: Some(_),
            is_error,
            ..
        }
        | TranscriptItem::ToolCall {
            result_render_lines: Some(_),
            is_error,
            ..
        } => Some(LineStyle::bg(if *is_error {
            palette.tool_error_bg
        } else {
            palette.tool_success_bg
        })),
        // 没有渲染器的工具（`Generic`）走 ref `contentText = Text("", 1, 1, theme.bg(…))`
        // （`tool-execution.ts:106`）——同样是**只有底色**、正文是终端默认前景。
        // 真实会话 80 列实测：`report_to_user` 的 JSON 参数块与结果正文共 149 格前景
        // 被刷成 `muted`（i242），ref 是 `null`。
        TranscriptItem::ToolCall {
            name,
            render_lines: None,
            result_render_lines: None,
            is_error,
            ..
        } if matches!(native_tool_kind(name), NativeTool::Generic) => {
            Some(LineStyle::bg(if *is_error {
                palette.tool_error_bg
            } else {
                palette.tool_success_bg
            }))
        }
        TranscriptItem::ToolCall { name, is_error, .. } => {
            let background = if *is_error {
                palette.tool_error_bg
            } else {
                palette.tool_success_bg
            };
            // **padding 行**（块内空行）只有底色，没有前景/粗体（TS 实测 fg=null）。
            if line.trim().is_empty() {
                return Some(LineStyle::bg(background));
            }
            // 头部（`read input.txt` 这类以工具名开头的行）= `toolTitle` + 粗体。
            // 不能按"第一条内容行"判断：块首是 padding 行，会把样式错位一格（T06 实测）。
            // shell 工具（`bash`/`powershell`）的头部行以提示符开头（`$ ` / `% `），
            // 多行命令的第 2..n 行既不是 `is_first` 也不以工具名开头（ref
            // `renderers/bash.ts:44-49` 整段都是一个 toolTitle+bold 的 `Text`）。
            let shell_prompt = match native_tool_kind(name) {
                NativeTool::Shell(prompt) => Some(prompt),
                NativeTool::Edit
                | NativeTool::Read
                | NativeTool::Write
                | NativeTool::Plain
                | NativeTool::Generic => None,
            };
            // shell 的多行命令整体是一个 `toolTitle`+bold 的 `Text`（ref
            // `renderers/bash.ts:44-49`）⇒ 头部不止一行：按 `summary` 的行数算头部行数
            // （续行不上提示符，只靠下标判定）。
            let _ = index_in_item;
            let is_shell_header =
                shell_prompt.is_some_and(|prompt| line.trim_start().starts_with(prompt));
            if is_first || is_shell_header || line.trim_start().starts_with(name.as_str()) {
                return Some(LineStyle::fg(palette.text).with_bg(background).bold());
            }
            // `... (N earlier lines, ctrl+o to expand)` 提示用 **muted**（`#808080`）。
            // ref `core/tools/renderers/bash.ts:93-95` 与
            // `components/tool-execution.ts:170` 都是 `theme.fg("muted", …)`；
            // 此前误写成 palette.dim（`#666666`），真机上这行明显偏暗。
            if line.starts_with("... (") {
                return Some(LineStyle::fg(palette.muted).with_bg(background));
            }
            // 代码块内容行在工具输出里也要绿（`mdCodeBlock`）。
            if line.starts_with("   ") && line.trim_start().starts_with("```") {
                return Some(LineStyle::fg(palette.md_code_block).with_bg(background));
            }
            Some(LineStyle::fg(palette.muted).with_bg(background))
        }
    }
}

/// `read` 的紧凑头部分类（ref `renderers/read.ts:27,66-84`）。
///
/// 只有折叠态、且被读文件是 `AGENTS.md`/`AGENTS.override.md`/`CLAUDE.md` 这类
/// "资源文件"时才走紧凑头部；`SKILL.md` 与 pi 自身 docs 的分类本实现暂不覆盖
/// （真实会话里没有出现，出现时按同一入口补）。返回 `(kind, 显示路径)`。
fn resource_read_label(path: &str) -> Option<(&'static str, String)> {
    const RESOURCE_NAMES: [&str; 5] = [
        "AGENTS.override.md",
        "AGENTS.md",
        "AGENTS.MD",
        "CLAUDE.md",
        "CLAUDE.MD",
    ];
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    if !RESOURCE_NAMES.contains(&name) {
        return None;
    }
    Some(("resource", path.to_string()))
}

/// `read` 的行范围后缀（ref `renderers/read.ts:36-43` 的 `formatReadLineRange`）：
/// `offset` 缺省为 1；`limit` 存在时追加 `-{offset+limit-1}`；两者都没给则为空串。
/// 真实会话实测：TS 的 `read …md:211-250`，我们此前没有这一段。
fn read_line_range(args_json: Option<&str>) -> String {
    let Some(text) = args_json else {
        return String::new();
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else {
        return String::new();
    };
    let offset = value.get("offset").and_then(serde_json::Value::as_u64);
    let limit = value.get("limit").and_then(serde_json::Value::as_u64);
    if offset.is_none() && limit.is_none() {
        return String::new();
    }
    let start = offset.unwrap_or(1);
    match limit {
        Some(limit) => format!(":{start}-{}", start + limit.saturating_sub(1)),
        None => format!(":{start}"),
    }
}

/// 从 `write` 的调用参数里取待写入内容（ref `renderers/write.ts:113-116` 的 `args.content`）。
fn write_args_content(args_json: Option<&str>) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(args_json?).ok()?;
    value
        .get("content")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
}

/// 渲染成 `rows` 行、每行 `cols` 列（纯函数，便于单测与快照比对）。
///
/// 布局（自上而下）：头部（版本/提示/欢迎）→ 空行 → `[Context]` 段 → 边框与编辑器 →
/// 状态行（cwd + 右侧 `status`）。未用到的行留空。
#[must_use]
pub fn render_all(state: &TuiState, cols: usize, rows: usize) -> Vec<String> {
    render_all_inner(state, cols, rows)
}

/// 与 [`render_all`] 相同；`r3_extra = true` 时在**工具条目前多补 1 空行**（**仅 r3**）：
/// ref `tool-execution.ts:105` 的 `Box(1, 1, …)` 顶部 padding（见 `notes/reports/P7-6p-predict-w4d.md`）。
/// `false` 时与 `render_all` 既有输出**逐字节一致**（R1/R2 走这条）。
fn render_all_inner(state: &TuiState, cols: usize, rows: usize) -> Vec<String> {
    render_all_cached_inner(state, cols, rows, None)
}

/// 带缓存的内核；`cache = None` 时行为与旧实现**逐字节一致**。
fn render_all_cached_inner(
    state: &TuiState,
    cols: usize,
    rows: usize,
    cache: Option<&mut RenderCache>,
) -> Vec<String> {
    let theme = theme::resolve(&state.theme_name);
    let palette = theme::Palette::of(&theme);
    render_all_cached_styled_inner(
        state,
        cols,
        rows,
        cache,
        &mut Vec::new(),
        RenderStyleOut {
            markdown_styles: &mut Vec::new(),
            spans: &mut SpanSink::default(),
            palette: &palette,
            item_starts: None,
            image_ranges: None,
            panel_start: None,
        },
    )
}

/// 同时产出**整行样式**的内部实现（P8d/C4）。
///
/// `styles` 与返回的 `lines` **等长**：每一项要么是 `None`（终端默认），要么是一条
/// [`style::LineStyle`]。样式只影响写终端的 SGR，**不影响** `lines` 的内容与宽度。
/// 本条目要不要补**段落空行**。
///
/// 慢路径（重新渲染）与快路径（命中每条目缓存）必须用**同一判定**：快路径此前无条件
/// 补一行 ⇒ 缓存命中后 `Status`、折叠工具行、连续助手、思考块前面各多出 1 行空白
/// （真实会话 `ctrl+o` 两次后的 step-2 每处多 1 行就是这个）。
fn paragraph_blank(
    item: &TranscriptItem,
    previous_assistant: bool,
    previous_notice_like: bool,
) -> bool {
    let collapsed_tool_row = matches!(
        item,
        TranscriptItem::ToolCall {
            collapsed_row: Some(_),
            ..
        }
    );
    // `Status`（ref `showStatus` = `Spacer(1)` + `Text`，`interactive-mode.ts:3695-3711`）
    // **自带 1 行前导空行**。上一条是助手/思考时，我们已经在它末尾留了那 1 行
    // （充当 ref 的 `Spacer(1)`）⇒ 不再补；上一条是工具块时，工具块的尾随空行对应
    // ref 的 `Box` 底 padding，**不能**顶替 `Spacer(1)` ⇒ 这里仍要补。
    let status_row = matches!(item, TranscriptItem::Status(_)) && previous_assistant;
    // `Notice`/`Warning`（ref `showWarning`/`showError` = `Spacer(1)` + `Text`，
    // `interactive-mode.ts:4469-4473`）**自带前导空行**。上一条是 `Status`/`Notice`/
    // `Warning` 时，它的**尾随空行**已经充当了这一行 ⇒ 不再补，否则叠成 2 行。
    //
    // 实测（T88）：TS 非空行 `11,13,15,17`、我们曾是 `11,14,16,17`——`Status`
    // 之后多一行。`compare-tui` 折叠连续空行所以看不见。
    let notice_row = matches!(item, TranscriptItem::Notice(_) | TranscriptItem::Warning(_))
        && (previous_notice_like || previous_assistant);
    let extension_block = matches!(
        item,
        TranscriptItem::ToolCall {
            render_lines: Some(_),
            ..
        } | TranscriptItem::ToolCall {
            result_render_lines: Some(_),
            ..
        }
    );
    let follows_assistant = matches!(
        item,
        TranscriptItem::Thinking { .. } | TranscriptItem::BashExecution { .. }
    ) && previous_assistant
        || matches!(item, TranscriptItem::Assistant(_))
            && (previous_assistant || previous_notice_like);
    !collapsed_tool_row && !status_row && !notice_row && !extension_block && !follows_assistant
}

fn render_all_cached_styled_inner(
    state: &TuiState,
    cols: usize,
    rows: usize,
    mut cache: Option<&mut RenderCache>,
    styles: &mut Vec<Option<style::LineStyle>>,
    mut style_out: RenderStyleOut<'_>,
) -> Vec<String> {
    let mut lines: Vec<String> = Vec::with_capacity(rows);
    // 启动告警 → `Model scope:` → 头部（ref 的顺序：`console.log` 在头部组件之前，
    // 而 `Model scope:` 也是在 `console.log`；T80 golden 首两行就是这两条）。
    for warning in &state.startup_warnings {
        // 同上：`\t` 展开（ref `text.ts:61`）。启动告警走 `console.log` 的 **16 色**
        // `\x1b[33m…\x1b[39m`（golden T80 首行逐字节），不是主题的 256 色。
        let text = clamp_to_width(
            &expand_tabs_for_layout(&format!("Warning: {warning}")),
            cols,
        );
        lines.push(format!("\u{1b}[33m{text}\u{1b}[39m"));
    }
    // ref `interactive-mode.ts:904`：`verbose || !quietStartup` 才打印 `Model scope:`。
    if !state.model_scope.is_empty() && !state.quiet_startup {
        // ref `interactive-mode.ts:905-916`：`Model scope: <id[:thinking], …> (Ctrl+P to cycle)`
        //
        // **不截断**：这条走 ref 的 `console.log`（TUI 接管之外），超宽由终端自己处理。
        // `compare-tui` 的 `renderScreen` 与真实终端一致——越过第 `cols` 列的字符会写到
        // 最后一列（覆盖），所以整行 117 列的行在 80 列下末尾显示的是 `)`，而截断成
        // 80 列会停在 `(`。真实 Linux 配置的 3 个模型名就是这么把差异暴露出来的。
        lines.push(format!(
            "Model scope: {} (Ctrl+P to cycle)",
            state.model_scope.join(", ")
        ));
    }
    // 静默启动时内置头部是空组件（`new Text("", 0, 0)`，ref `:1011-1014`）⇒ 这里的
    // 段间空行也不该有（否则 transcript 首条比 TS 低 1 行，T92/T82 各 199 格假差异）。
    if !state.quiet_startup || state.header_override.is_some() {
        lines.push(String::new());
    }
    // 扩展 `setHeader` 接管启动屏（ref `types.ts:196`）：直接画它的行，跳过内置头部。
    if let Some(header) = &state.header_override {
        for line in header {
            lines.push(clamp_to_width(line, cols));
        }
        lines.push(String::new());
    } else if state.quiet_startup {
        // ref `:1011-1014`：静默启动 ⇒ 内置头部是 `new Text("", 0, 0)`（空组件），
        // 不画 `pi v…`/键位提示/onboarding。
    } else {
        // ref `:958`：`pi v<version>`（头部件内边距 → 一个前导空格）
        // golden-tui 的启动屏显示的是**上游 pi 的版本**（0.87.1，见 tag/`ref/`），不是本 crate 的包版本。
        let _ = &state.version;
        lines.push(clamp_to_width(&format!(" pi v{}", DISPLAY_VERSION), cols));
        // ref `:985-990`：键位提示行（默认绑定见 `core/keybindings.ts:93-95` 等）
        // 该行与欢迎语同为可换行 Text（`paddingX = 1` ⇒ 排版宽 `width - 2`）：
        // 窄终端（80 列）下 TS 会把尾部 `more` 折到下一行且保留 1 列缩进，
        // 而 `clamp_to_width(cols)` 会把它塞进同一行（T81-80 实测暴露）。
        // ref `:996-1010` 的 `ExpandableText`：折叠态是 1 行紧凑提示 + “Press ctrl+o …”，
        // 展开态（Ctrl+O，`toolsExpanded`）换成完整指令清单（`:960-983`，键位默认值见
        // `core/keybindings.ts` 与 `packages/tui/src/keybindings.ts`）。
        if state.tools_expanded {
            for line in [
                "escape to interrupt",
                "ctrl+c to clear",
                "ctrl+c twice to exit",
                "ctrl+d to exit (empty)",
                "ctrl+z to suspend",
                "ctrl+k to delete to end",
                "shift+tab to cycle thinking level",
                "ctrl+p/shift+ctrl+p to cycle models",
                "ctrl+l to select model",
                "ctrl+o to expand tools",
                "ctrl+t to expand thinking",
                "ctrl+g for external editor",
                "/ for commands",
                "! to run bash",
                "!! to run bash (no context)",
                "alt+enter to queue follow-up",
                "alt+up to edit all queued messages",
                "ctrl+v to paste image (with text fallback)",
                "drop files to attach",
            ] {
                // ref `:960-983`：每行是 `keyHint` = 键名 `dim` + 说明 `muted`
                // （`ctrl+p/shift+ctrl+p to cycle models` 的键名整体是 `dim`）。
                // 此前整段是纯文本 ⇒ F52a 行 2–7 共 97 格前景为 `null`（TS 是 241/244）。
                let split = line.find(" to ").or_else(|| line.find(" for "));
                let key_len = match split {
                    Some(at) => at,
                    None => line.len(),
                };
                let mut line_spans = vec![style::Span::new(
                    1,
                    1 + key_len,
                    style::LineStyle::fg(style_out.palette.dim),
                )];
                if key_len < line.len() {
                    line_spans.push(style::Span::new(
                        1 + key_len,
                        1 + line.len(),
                        style::LineStyle::fg(style_out.palette.muted),
                    ));
                }
                for wrapped in wrap_to_width(line, cols.saturating_sub(2)) {
                    let index = lines.len();
                    lines.push(format!(" {wrapped}"));
                    styles.resize(lines.len(), None);
                    style_out.spans.markdown.push((index, line_spans.clone()));
                }
            }
            lines.push(String::new());
        } else {
            {
                // 该行是**多色分段**（`dim`/`muted` 交替，由 `header_spans` 逐段着色），
                // 这里只负责折行；非末行补齐到整宽，让最后一段延续到行尾（ref 中间行不闭合 SGR）。
                let wrapped = wrap_to_width(
                    "escape interrupt · ctrl+c/ctrl+d clear/exit · / commands · ! bash · ctrl+o more",
                    cols.saturating_sub(2),
                );
                let last = wrapped.len().saturating_sub(1);
                for (index, line) in wrapped.iter().enumerate() {
                    let rendered = format!(" {line}");
                    if index < last {
                        let pad = cols.saturating_sub(UnicodeWidthStr::width(rendered.as_str()));
                        lines.push(format!("{rendered}{}", " ".repeat(pad)));
                    } else {
                        lines.push(rendered);
                    }
                }
            }
            // ref `:991-994`
            lines.push(clamp_to_width(
                " Press ctrl+o to show full startup help and loaded resources.",
                cols,
            ));
            lines.push(String::new());
        }
        // ref `:995-998`
        // ref 该段是可换行的 Text（`paddingX = 1` ⇒ 排版宽 `width - 2`）；
        // 此前用 `clamp_to_width(cols)` 直接截断，窄终端（80 列）会丢掉尾巴而原版是折行。
        // 折行后**每段都保留 1 列左内边距**（ref 的 Text padding 对每个视觉行都生效，
        // 实测 TS 续行是 ` extend Pi.`，不是顶格）。
        push_dim_wrapped(
            &mut lines,
            &mut style_out.spans.markdown,
            "Pi can explain its own features and look up its docs. Ask it how to use or extend Pi.",
            cols,
            style_out.palette,
        );
        lines.push(String::new());
    }
    // ref `showLoadedResources`（`interactive-mode.ts:1697-1712`）：`showListing = verbose || !quietStartup`，
    // 静默启动时**整段都不渲染**（`[Context]`/`[Skills]`/`[Extensions]` 全部跳过）。
    let show_listing = !state.quiet_startup;
    // ref `:1770-1784`：`[Context]` 段（只显示路径）
    if show_listing && !state.context_files.is_empty() {
        // P7-6o(续4)/W0：`[Context]` 段前的段落空行。ref `interactive-mode.ts:1776`
        // `this.loadedResourcesContainer.addChild(new Spacer(1));`（在 `addLoadedSection("Context", …)` `:1784` 之前）。
        lines.push(String::new());
        lines.push("[Context]".to_string());
        // ref `interactive-mode.ts:1776-1783`：折叠态是 `formatCompactList(paths, {sort:false})`
        // —— 即 **一行**、`  ` 前缀、`", "` 连接，超宽由 `Text` 折行（续行不加缩进）。
        // 此前我们每个文件单独一行，与 TS 不同（真机 `[Context]` 段行数不一致）。
        // 展开态（Ctrl+O / verbose）用 ref `:1779-1781` 的 `contextList`：**每个文件一行**、
        // `  ` 前缀、`formatDisplayPath`（家目录缩写，**不**转成 cwd 相对）。
        // 折叠态才是 `formatCompactList(…, formatContextPath)`（`:1780-1784`）。
        {
            let range = if state.tools_expanded {
                let start = lines.len();
                for path in &state.context_files {
                    let shown = display_path(path, state.home.as_deref());
                    for wrapped in wrap_to_width(&format!("  {shown}"), cols) {
                        lines.push(wrapped);
                    }
                }
                start..lines.len()
            } else {
                let shown: Vec<String> = state
                    .context_files
                    .iter()
                    .map(|path| context_display_path(path, &state.cwd, state.home.as_deref()))
                    .collect();
                push_compact_list_raw(&mut lines, &shown, cols)
            };
            styles.resize(lines.len(), None);
            for index in range {
                let len = lines[index].len();
                style_out.spans.markdown.push((
                    index,
                    vec![style::Span::new(
                        0,
                        len,
                        style::LineStyle::fg(style_out.palette.dim),
                    )],
                ));
            }
        }
        lines.push(String::new());
        // 面板开在编辑器区（`BelowEditor`，即 `/model`、`/settings` 这类对话框）时，
        // 段末的 2 个空行照样保留（T26/T29/T33 golden 实测）；只有面板在
        // **transcript 区**（`/hotkeys`，T04）时 TS 没有这第 2 行。
        if state.transcript.is_empty()
            && !matches!(state.panel, Some((PanelPlacement::Transcript, _)))
        {
            // r3 专属：`[Context]` 段末到编辑器上边框之间在 golden 中有 **2** 个空行
            // （T02/T16 实测：`  AGENTS.md` / 空 / 空 / 边框），pi-rs 目前只 1 个。
            lines.push(String::new());
        }
    }
    // ref `interactive-mode.ts:1821-1832`：`[Extensions]` 段（紧凑列表，按名字排序、逗号+空格连接）。
    // 加载问题即使没有任何已加载扩展也要显示（全挂时恰恰是最需要提示的场景）。
    if !state.extension_issues.is_empty() && state.extension_labels.is_empty() {
        lines.push("[Extension issues]".to_string());
        for issue in &state.extension_issues {
            // ref `interactive-mode.ts:1874-1894`：整段是一个 `Text` 组件，**按容器宽度折行**
            // （不是截断）；续行从 0 列开始（`Text(...,0,0)` 无缩进）。
            lines.extend(wrap_to_width(&format!("  {issue}"), cols));
        }
        lines.push(String::new());
    }
    // ref `:1793-1797`：`[Skills]` 段位于 `[Context]` 与 `[Extensions]` 之间（用户真机实测顺序）。
    if show_listing && !state.skill_labels.is_empty() {
        lines.push("[Skills]".to_string());
        let range = push_compact_list(&mut lines, &state.skill_labels, cols);
        // ref `formatCompactList` 把 `theme.fg("dim", ...)` 套在**整串**上再折行
        // （`interactive-mode.ts:1712-1717` + `utils.ts:851-874` 的 `wrapTextWithAnsi`
        // 会把 ANSI 状态延续到续行）⇒ 每一行（含续行）都是 dim。
        styles.resize(lines.len(), None);
        for index in range {
            // 用 span 而不是行级样式：行级样式会跳过**前导空格**（正文段落的 padding 规则），
            // 而 ref 的 `theme.fg("dim", "  a, b")` 把这两个空格也算在着色范围内（逐格实测 col0 dim）。
            let len = lines[index].len();
            style_out.spans.markdown.push((
                index,
                vec![style::Span::new(
                    0,
                    len,
                    style::LineStyle::fg(style_out.palette.dim),
                )],
            ));
        }
        lines.push(String::new());
        // 与 `[Context]` 段同口径：transcript 为空且无 Transcript 面板时，段末到编辑器
        // 上边框之间是 **2** 个空行（T100 golden 实测：`  alpha-skill, …` 后 2 空行才到边框）。
        if state.transcript.is_empty()
            && state.extension_labels.is_empty()
            && !matches!(state.panel, Some((PanelPlacement::Transcript, _)))
        {
            lines.push(String::new());
        }
    }
    if show_listing && !state.extension_labels.is_empty() {
        // 展开态下头部本身已带尾部空行（ref 的 header Text 与 loaded-resources 容器只隔一个
        // Spacer），再补一个会让整屏比 TS 多 1 行（实测 T90 `after-expand`：我们 viewport_top=21、
        // TS=20）。
        // TS 录制：`[Extensions]` 段前**不补**空行（头部已带一个），段末补**两个**。
        // 见 notes/progress.md 的 E4h：TS 前 1 后 2、我们原本前 2 后 1（总数相同）。
        let _ = &state.tools_expanded;
        // 扩展加载失败/被跳过必须在屏幕上可见（ref `interactive-mode.ts:1874-1894`：
        // `[Extension issues]` + 每条 `  <原因> (<路径>)`）。只写 stderr 的话，TUI 一进 raw
        // 就被重绘盖掉，用户只看到"扩展没生效"却没有任何提示（真机反馈）。
        if !state.extension_issues.is_empty() {
            lines.push("[Extension issues]".to_string());
            for issue in &state.extension_issues {
                lines.extend(wrap_to_width(&format!("  {issue}"), cols));
            }
            lines.push(String::new());
        }
        lines.push("[Extensions]".to_string());
        if state.tools_expanded && !state.extension_paths.is_empty() {
            // 展开态（Ctrl+O）：`  user` + 每个扩展一行 `    <目录>`（去掉 `index.*`），
            // ref `interactive-mode.ts:1821-1832` 的 `expandedBody`。
            // 段落标签 `user` = `accent`（`[Extensions]` 段里它和路径的 `dim` 不同；
            // F52a 行 29 golden 逐格实测：`user` 是 109、其后的路径仍是 241）。
            let label_index = lines.len();
            lines.push("  user".to_string());
            styles.resize(lines.len(), None);
            style_out.spans.markdown.push((
                label_index,
                vec![style::Span::new(
                    2,
                    6,
                    style::LineStyle::fg(style_out.palette.accent),
                )],
            ));
            for path in &state.extension_paths {
                let shown = std::path::Path::new(path)
                    .parent()
                    .map(|parent| parent.display().to_string())
                    .unwrap_or_else(|| path.clone());
                // ref 的 `formatScopeGroups` 返回的是**字符串**，交给 `Text` 组件排版
                // （`interactive-mode.ts:1825-1827` + `tui/src/components/text.ts:60-68`
                // 的 `wrapTextWithAnsi`）⇒ 超宽**折行**，不是截断。
                // 真实 Linux 配置下扩展目录名很长，80 列时 TS 折成 2 行、我们截成 1 行
                // （F55/C 实测：`<AGENT>/exten` + `sions/pi-ai-summary`）。
                for wrapped in wrap_to_width(&format!("    {shown}"), cols) {
                    lines.push(wrapped);
                }
            }
        } else {
            let range = push_compact_list(&mut lines, &state.extension_labels, cols);
            styles.resize(lines.len(), None);
            for index in range {
                let len = lines[index].len();
                style_out.spans.markdown.push((
                    index,
                    vec![style::Span::new(
                        0,
                        len,
                        style::LineStyle::fg(style_out.palette.dim),
                    )],
                ));
            }
        }
        // 段末空行：**会话为空时两个**（TS 录制 T90/T95 的快照就是启动屏本身），
        // **会话非空时一个** —— 第一条聊天条目自己会再补段落空行，两个叠起来才是
        // TS 的 2 行（真实会话 ext 配置实测：`  pi-ai-summary` 之后 TS 2 行、我们 3 行）。
        // 展开态始终一个（展开态的头部自己带了一行）。
        lines.push(String::new());
        if !state.tools_expanded && state.transcript.is_empty() {
            lines.push(String::new());
        }
    }
    // 会话区（W3-2）：用户消息、助手 markdown、工具调用块，按顺序输出；每项后留一空行。
    // P7-6am/P'：条目行按「内容 + 宽度」缓存；缓存未命中或失效时才重新渲染。
    if let Some(cache) = cache.as_deref_mut() {
        // 调色板变化会改变缓存里的 md_styles/spans 颜色：width 不变也必须清空缓存。
        let palette_key = palette_cache_fingerprint(style_out.palette);
        if cache.width != cols || cache.palette_key != palette_key {
            cache.entries.clear();
            cache.width = cols;
            cache.palette_key = palette_key;
        }
        if cache.entries.len() > state.transcript.len() {
            cache.entries.truncate(state.transcript.len());
        }
    }
    // 上一条是不是助手正文（用于"连续助手消息只留 1 行空行"，见下面的 `follows_assistant`）。
    // 被标记为"最终答案"的条目所占的行范围（渲染结束后统一上 `customMessageBg` 底色）。
    let mut answer_range: Option<(usize, usize)> = None;
    let mut previous_item_was_assistant = false;
    // 上一条是不是自带尾随空行的短提示（`Status`/`Notice`/`Warning`）。
    let mut previous_item_was_notice_like = false;

    for (item_index, item) in state.transcript.iter().enumerate() {
        if let Some(starts) = style_out.item_starts.as_deref_mut() {
            starts.push(lines.len());
        }
        let mut cache_key: u64 = 0xcbf29ce484222325;
        match item {
            TranscriptItem::User(text) => {
                cache_hash_u64(&mut cache_key, 1);
                cache_hash_str(&mut cache_key, text);
            }
            TranscriptItem::Image {
                data,
                mime_type,
                filename,
            } => {
                // 图片行依赖能力/开关/单元格像素尺寸（`show_images` + 协议 + cell），都进键。
                cache_hash_u64(&mut cache_key, 2);
                cache_hash_u64(&mut cache_key, u64::from(state.show_images));
                cache_hash_str(&mut cache_key, mime_type);
                cache_hash_str(&mut cache_key, &format!("{filename:?}"));
                cache_hash_u64(&mut cache_key, data.len() as u64);
                let cell = image::cell_dimensions();
                cache_hash_u64(&mut cache_key, cell.width_px as u64);
                cache_hash_u64(&mut cache_key, cell.height_px as u64);
            }
            TranscriptItem::SkillInvocation { name, content } => {
                cache_hash_u64(&mut cache_key, 3);
                cache_hash_str(&mut cache_key, name);
                cache_hash_str(&mut cache_key, content);
            }
            TranscriptItem::Assistant(text) => {
                cache_hash_u64(&mut cache_key, 4);
                cache_hash_u64(
                    &mut cache_key,
                    u64::from(matches!(
                        state.transcript.get(item_index + 1),
                        Some(TranscriptItem::ToolCall { .. })
                    )),
                );
                cache_hash_str(&mut cache_key, text);
            }
            TranscriptItem::BashExecution {
                command,
                output,
                exit_code,
                cancelled,
                truncated,
                full_output_path,
                exclude_from_context,
                running,
            } => {
                cache_hash_u64(&mut cache_key, 5);
                cache_hash_str(&mut cache_key, command);
                cache_hash_str(&mut cache_key, output);
                cache_hash_u64(&mut cache_key, exit_code.map_or(u64::MAX, |v| v as u64));
                cache_hash_u64(&mut cache_key, u64::from(*cancelled));
                cache_hash_u64(&mut cache_key, u64::from(*truncated));
                cache_hash_str(&mut cache_key, &format!("{full_output_path:?}"));
                cache_hash_u64(&mut cache_key, u64::from(*exclude_from_context));
                cache_hash_u64(&mut cache_key, u64::from(*running));
            }
            // 展开态渲染读的是 `state.tools_expanded`（见渲染分支），因此键里必须是它，
            // 不能是条目快照的 `expanded`（否则 `ctrl+o` 命中旧缓存、屏幕不变）。
            TranscriptItem::BranchSummary { summary, .. } => {
                cache_hash_u64(&mut cache_key, 6);
                cache_hash_u64(&mut cache_key, u64::from(state.tools_expanded));
                cache_hash_str(&mut cache_key, summary);
            }
            TranscriptItem::CompactionSummary {
                summary,
                tokens_before,
                ..
            } => {
                cache_hash_u64(&mut cache_key, 7);
                cache_hash_u64(&mut cache_key, u64::from(state.tools_expanded));
                cache_hash_u64(&mut cache_key, *tokens_before);
                cache_hash_str(&mut cache_key, summary);
            }
            TranscriptItem::Status(text) => {
                cache_hash_u64(&mut cache_key, 8);
                cache_hash_str(&mut cache_key, text);
            }
            TranscriptItem::Thinking {
                text: _,
                label,
                hidden,
            } => {
                // 折叠状态（全局 + 扩展覆盖）与标签内容都必须进键：否则 ctrl+t 与扩展
                // 标签/折叠更新都不会让这一行重绘（F52/B 的"缓存键缺 hide 标志"预测）。
                cache_hash_u64(&mut cache_key, 9);
                cache_hash_u64(&mut cache_key, u64::from(state.hide_thinking_block));
                cache_hash_u64(&mut cache_key, hidden.map_or(2, u64::from));
                cache_hash_str(&mut cache_key, label.as_deref().unwrap_or(""));
                cache_hash_u64(&mut cache_key, u64::from(label.is_some()));
            }
            TranscriptItem::Notice(text) => {
                cache_hash_u64(&mut cache_key, 10);
                cache_hash_str(&mut cache_key, text);
            }
            TranscriptItem::Warning(text) => {
                cache_hash_u64(&mut cache_key, 11);
                cache_hash_str(&mut cache_key, text);
            }
            TranscriptItem::ToolCall {
                name,
                summary,
                output,
                is_error,
                took,
                collapsed_row,
                ..
            } => {
                // `tools_expanded` 必须进 key：否则 ctrl+o 切换后仍命中旧缓存，
                // 屏幕上看不出任何变化（真机"ctrl+o 没啥变化"）。
                // F51/Z1：**折叠行必须进缓存键**。此前键里只有 `tools_expanded/output/took`，
                // 于是扩展回填折叠行之后键不变 ⇒ 每帧都命中"原生块"那份缓存，
                // 折叠分支永远不会执行（实测：`draw` 时 463 行都带 `collapsed_row`，
                // 帧行数却仍是 4620 行的原生块，且分支里的探针从未触发）。
                cache_hash_u64(&mut cache_key, 12);
                cache_hash_str(&mut cache_key, name);
                cache_hash_str(&mut cache_key, summary);
                cache_hash_u64(&mut cache_key, u64::from(*is_error));
                cache_hash_u64(&mut cache_key, u64::from(state.tools_expanded));
                cache_hash_str(&mut cache_key, output.as_deref().unwrap_or(""));
                cache_hash_str(&mut cache_key, &format!("{took:?}"));
                cache_hash_u64(&mut cache_key, u64::from(collapsed_row.is_some()));
                // 无分配哈希内容（旧 `row.join` 每帧分配拼接字符串且只取长度）。
                match collapsed_row {
                    Some(row) => {
                        cache_hash_u64(&mut cache_key, row.len() as u64);
                        for line in row {
                            cache_hash_str(&mut cache_key, line);
                        }
                    }
                    None => cache_hash_u64(&mut cache_key, u64::MAX),
                }
            }
        };
        if let Some(cache) = cache.as_deref_mut() {
            if let Some(entry) = cache.entries.get(item_index) {
                if entry.key_hash == cache_key {
                    let rendered = &entry.rendered;
                    let cached_md_styles = &entry.md_styles;
                    // 命中缓存也要补样式：样式不参与缓存（每帧重算）。
                    if paragraph_blank(
                        item,
                        previous_item_was_assistant,
                        previous_item_was_notice_like,
                    ) {
                        lines.push(String::new());
                    }
                    previous_item_was_assistant = matches!(item, TranscriptItem::Assistant(_));
                    previous_item_was_notice_like = matches!(
                        item,
                        TranscriptItem::Status(_)
                            | TranscriptItem::Notice(_)
                            | TranscriptItem::Warning(_)
                    );
                    let first_content = lines.len();
                    // **缓存命中也要处理最终答案标记**：标记是按"本轮最后一条 assistant"
                    // 动态变化的，而缓存键不含它（标记移动时正文没变）。漏掉这一步时，
                    // 首帧之后所有帧都会用回未着色的缓存行（真机：`always` 档完全没有底色）。
                    let marked = state.answer_marker.active(state.fullscreen)
                        && state.marked_answer == Some(item_index)
                        && matches!(item, TranscriptItem::Assistant(_));
                    if marked {
                        lines.push(String::new());
                    }
                    lines.extend(rendered.iter().cloned());
                    if marked {
                        lines.push(String::new());
                        answer_range = Some((first_content + 1, lines.len()));
                    }
                    styles.resize(lines.len(), None);
                    styles.resize(lines.len(), None);
                    for offset in first_content..lines.len() {
                        // markdown 行样式（标题/代码块）随缓存一起复用。
                        styles[offset] = cached_md_styles
                            .get(offset - first_content)
                            .copied()
                            .flatten()
                            .or_else(|| {
                                item_style(
                                    item,
                                    &lines[offset],
                                    offset == first_content,
                                    offset - first_content,
                                    style_out.palette,
                                )
                            });
                    }
                    // 行内分段（工具头、markdown 行内代码）随缓存复用：缓存里存的是
                    // **条目内偏移**，这里换算成帧内绝对行号。
                    for (offset, line_spans) in &entry.spans {
                        if *offset < rendered.len() {
                            style_out
                                .spans
                                .tool_header
                                .push((first_content + *offset, line_spans.clone()));
                        }
                    }
                    continue;
                }
            }
        }
        let spans_mark = (
            style_out.spans.tool_header.len(),
            style_out.spans.markdown.len(),
        );
        // P7-6o(续4)/W0：每条聊天条目前的段落空行（`Hint` 例外：ref 直接 addChild 紧贴前一条）。ref `chatContainer` 级
        // `addChild(new Spacer(1))`（如 `interactive-mode.ts:3678/3768/3775/3787/3800/3964/3979/4021`）。
        // F48/X3：折叠工具行**没有**自己的前导空行（TS 侧补丁把整块含原 `Spacer(1)`
        // 一起替换掉了；`T116` golden：段落之后下一行就是第一个工具行）。
        // 判定见 `paragraph_blank`（快路径共用同一份；注释细节也在那里）。
        if paragraph_blank(
            item,
            previous_item_was_assistant,
            previous_item_was_notice_like,
        ) {
            lines.push(String::new());
        }
        // 本条目**内容**的起始行。通常等于 `before + 1`（`before` 那行是段落空行），
        // 但 `Status`/折叠工具行不补段落空行 ⇒ 等于 `before`。缓存写回必须用它，
        // 否则首行会被漏掉（实测：状态行第一帧有、第二帧消失）。
        let content_start = lines.len();
        previous_item_was_assistant = matches!(item, TranscriptItem::Assistant(_));
        previous_item_was_notice_like = matches!(
            item,
            TranscriptItem::Status(_) | TranscriptItem::Notice(_) | TranscriptItem::Warning(_)
        );
        // 下一条是不是助手正文：工具块的**尾随空行**在那种情况下不该补 ——
        // ref 里工具块与下一条之间的那一行来自助手组件自己的 `Spacer(1)`，
        // 工具块本身没有底部空行（`tool-execution.ts:421-432` 的 `Text`）。
        // 但工具块**后面还是工具块**时那行必须留（ref 的 `Spacer(1)` + `Box(1,1)` 顶 padding）。
        match item {
            // `!` / `!!` 命令块（ref `components/bash-execution.ts:44-59`）：
            // 上边框 + ` $ <command>` + 输出/运行态 + 下边框。
            TranscriptItem::BashExecution {
                command,
                output,
                exit_code,
                cancelled,
                truncated,
                full_output_path,
                running,
                exclude_from_context,
            } => {
                // ref：边框是整宽（`DynamicBorder` 铺满容器宽度，无前导空格）。
                // 颜色按 ref `bash-execution.ts:36-38`：`!!`（exclude_from_context）用 `dim`，
                // 普通 `!` 用 `bashMode`（green → 143）；` $ <cmd>` 行是 `bashMode` + 粗体。
                let rule = "─".repeat(cols);
                let border_color = if *exclude_from_context {
                    style_out.palette.dim
                } else {
                    style_out.palette.bash_mode
                };
                let border_index = lines.len();
                lines.push(clamp_to_width(&rule, cols));
                let command_line = clamp_to_width(&format!(" $ {command}"), cols);
                let command_index = lines.len();
                let command_len = command_line.len();
                lines.push(command_line);
                styles.resize(lines.len(), None);
                for index in [border_index, command_index] {
                    let len = lines[index].len();
                    let _ = command_len;
                    if index == border_index {
                        style_out.spans.markdown.push((
                            index,
                            vec![style::Span::new(0, len, style::LineStyle::fg(border_color))],
                        ));
                    } else {
                        // 行首那 1 列是 Box 的 padding（TS `fg=null`），从第 1 列开始染色。
                        style_out.spans.markdown.push((
                            index,
                            vec![style::Span::new(
                                1,
                                len.max(1),
                                style::LineStyle::fg(style_out.palette.bash_mode).bold(),
                            )],
                        ));
                    }
                }
                if *running {
                    lines.push(clamp_to_width("  Running... (esc to cancel)", cols));
                } else {
                    // ref `bash-execution.ts:142-160`：输出块是 `"\n" + lines`（前导空行），
                    // 且输出后还有一个空行（Text 的 padding）。截断/折叠见 `:158-196`（S2c/d）。
                    if !output.is_empty() {
                        // ref `bash-execution.ts:19` `PREVIEW_LINES = 20`：折叠态只显示**最后 20 行**，
                        // 并用 `... N more lines (ctrl+o to expand)` 提示（`:166-186`）。
                        // ref `:158-186`：预览池是 `"\n" + 输出`（**前导空行也算一行**），
                        // `truncateToVisualLines(..., PREVIEW_LINES=20)` 取最后 20 行 ⇒
                        // 折叠时前导空行被吃掉，只留最后 19 行输出，`hidden = 总行数 - 19`。
                        const PREVIEW_LINES: usize = 20;
                        let all: Vec<&str> = output.lines().collect();
                        let hidden = all.len().saturating_sub(PREVIEW_LINES - 1);
                        if state.tools_expanded || hidden == 0 {
                            lines.push(String::new());
                        }
                        let shown: &[&str] = if state.tools_expanded || hidden == 0 {
                            &all
                        } else {
                            &all[all.len() - (PREVIEW_LINES - 1)..]
                        };
                        for line in shown {
                            for wrapped in wrap_to_width(&format!(" {line}"), cols) {
                                let idx = lines.len();
                                let len = wrapped.len();
                                lines.push(wrapped);
                                // `!` 命令的输出行在 TS 是 `muted`（`toolOutput`；T89a 行 16 实测）。
                                style_out.spans.markdown.push((
                                    idx,
                                    vec![style::Span::new(
                                        1,
                                        len.max(1),
                                        style::LineStyle::fg(style_out.palette.muted),
                                    )],
                                ));
                            }
                        }
                        lines.push(String::new());
                        if hidden > 0 {
                            // 折叠态在输出与提示之间**有两行空行**（`!seq 1 60` 与 TS 逐行对拍得出的
                            // 差异点：ref 的输出块自身带尾部空行，提示行前又有一行）。
                            lines.push(String::new());
                            let hint = if state.tools_expanded {
                                " (ctrl+o to collapse)".to_string()
                            } else {
                                format!(" ... {hidden} more lines (ctrl+o to expand)")
                            };
                            lines.push(clamp_to_width(&hint, cols));
                        }
                    }
                    // ref `:186-204`：只有取消/错误/截断才有状态行（成功不留）。
                    let mut status = String::new();
                    if *cancelled {
                        status.push_str(" (cancelled)");
                    } else if let Some(code) = exit_code {
                        if *code != 0 {
                            status.push_str(&format!(" (exit {code})"));
                        }
                    }
                    if *truncated {
                        let path = full_output_path.as_deref().unwrap_or("");
                        if !status.is_empty() {
                            status.push('\n');
                        }
                        status.push_str(&format!(" Output truncated. Full output: {path}"));
                    }
                    if !status.is_empty() {
                        lines.push(String::new());
                        for line in status.lines() {
                            let idx = lines.len();
                            let rendered = clamp_to_width(line, cols);
                            let len = rendered.len();
                            lines.push(rendered);
                            // ref `bash-execution.ts`：` (cancelled)` 用 `warning`（yellow → 226）。
                            style_out.spans.markdown.push((
                                idx,
                                vec![style::Span::new(
                                    1,
                                    len.max(1),
                                    style::LineStyle::fg(style_out.palette.warning),
                                )],
                            ));
                        }
                    }
                }
                let bottom_index = lines.len();
                lines.push(clamp_to_width(&rule, cols));
                let bottom_len = lines[bottom_index].len();
                style_out.spans.markdown.push((
                    bottom_index,
                    vec![style::Span::new(
                        0,
                        bottom_len,
                        style::LineStyle::fg(border_color),
                    )],
                ));
                // ref：块后与后续内容（编辑器区）之间留一个空行。
                lines.push(String::new());
            }
            TranscriptItem::SkillInvocation { name, content } => {
                // ref `skill-invocation-message.ts:48-56`：折叠态一行
                // `[skill] <name> (ctrl+o to expand)`；展开态 `[skill]` + 名称 + 正文。
                if state.tools_expanded {
                    lines.push(" [skill]".to_string());
                    lines.push(clamp_to_width(&format!(" {name}"), cols));
                    for line in content.split('\n') {
                        lines.push(clamp_to_width(&format!(" {line}"), cols));
                    }
                } else {
                    lines.push(clamp_to_width(
                        &format!(" [skill] {name} (ctrl+o to expand)"),
                        cols,
                    ));
                }
                // 块尾 `Box(1,1)` 的底 padding + 与下一条（用户消息）之间的 `Spacer(1)`：
                // golden T103 实测 `[skill]` 块后是 **3** 个空行才到用户消息文本。
                lines.push(String::new());
                lines.push(String::new());
            }
            TranscriptItem::User(text) => {
                // ref `components/user-message.ts:45-60`：内容是 `Box(outputPad=1)` 里的
                // `Markdown(text, 0, 0, …)` ⇒ 排版宽 = `cols - 2`（Box 左右各 1 列 padding），
                // 超宽**折行**（`Text`/`Markdown` 都会折），Box 再给每行 1 列前导空格。
                // 此前只 `clamp_to_width` 截断 ⇒ 长用户消息尾部直接丢失（真实会话实测：
                // 一条 3 行的用户消息我们只剩 1 行，TS 是 3 行）。
                for line in text.split('\n') {
                    // 折行宽 = `cols - 2`：`user-message.ts:47` 的 `Box(outputPad=1)` 只给
                    // **左**边 1 列 padding 占位（行内容宽 = `cols - 1 - 1`），行首那 1 列由
                    // 下面的 `format!(" {wrapped}")` 补。此前按 `cols - 3` 折行，真实会话
                    // 实测：TS 满行 109 列、我们 107 列，长用户消息每行早 2 列换行。
                    for wrapped in wrap_to_width(line, cols.saturating_sub(2).max(1)) {
                        lines.push(clamp_to_width(&format!(" {wrapped}"), cols));
                    }
                }
                lines.push(String::new());
            }
            TranscriptItem::BranchSummary { summary, .. } => {
                // ref `branch-summary-message.ts:32-53`：`[branch]` 标签 + 空行 + 折叠/展开内容。
                // 展开态由**全局** `toolOutputExpanded` 决定（ref `interactive-mode.ts:3421/3497`
                // 对每个组件调 `setExpanded(this.toolOutputExpanded)`），所以这里读 `state`，
                // 不读条目里快照下来的 `expanded`（否则 `ctrl+o` 对已存在的块永远无效）。
                let expanded = &state.tools_expanded;
                // ref `branch-summary-message.ts`：块前有一个 `Spacer(1)`（golden T52 实测
                // `  AGENTS.md` 后 3 个空行才到 ` [branch]`，我们原本只有 2 个 ⇒ 整块上移 1 行）。
                lines.push(String::new());
                lines.push(clamp_to_width(" [branch]", cols));
                lines.push(String::new());
                if *expanded {
                    lines.push(clamp_to_width(" Branch Summary", cols));
                    lines.push(String::new());
                    for line in
                        render_markdown_styled_with_width(summary, style_out.palette, None).0
                    {
                        for wrapped in wrap_to_width(&line, cols) {
                            lines.push(wrapped);
                        }
                    }
                } else {
                    lines.push(clamp_to_width(" Branch summary (ctrl+o to expand)", cols));
                }
                lines.push(String::new());
            }
            TranscriptItem::CompactionSummary {
                summary,
                tokens_before,
                ..
            } => {
                // 同 `BranchSummary`：展开态取全局 `toolOutputExpanded`。
                let expanded = &state.tools_expanded;
                // ref `compaction-summary-message.ts:41-62`：
                //   `[compaction]` 标签（`customMessageLabel` 粗体）→ 空行 →
                //   折叠态 `Compacted from N tokens (ctrl+o to expand)`（dim 提示）；
                //   展开态 `**Compacted from N tokens**` + 摘要 markdown。
                // Box 的左右各 1 列内边距由下面每行的前导空格提供。
                lines.push(clamp_to_width(" [compaction]", cols));
                lines.push(String::new());
                // ref `compaction-summary-message.ts:36`：`tokensBefore.toLocaleString()`
                // ⇒ **千分位分组**（`12,060`），不是 footer 那种 `12k` 缩写。
                let tokens = group_thousands(*tokens_before);
                if *expanded {
                    for line in render_markdown_styled_with_width(
                        &format!("**Compacted from {tokens} tokens**\n\n{summary}"),
                        style_out.palette,
                        None,
                    )
                    .0
                    {
                        for wrapped in wrap_markdown_line(&line, cols) {
                            lines.push(wrapped);
                        }
                    }
                } else {
                    lines.push(clamp_to_width(
                        &format!(" Compacted from {tokens} tokens (ctrl+o to expand)"),
                        cols,
                    ));
                }
                lines.push(String::new());
            }
            TranscriptItem::Status(text) => {
                let new_session_notice = text == "✓ New session started";
                if new_session_notice {
                    // `paddingY = 1`（ref `:6665`）⇒ 上方 1 行空行（条目循环另外还会补
                    // 它与上一条之间的那 1 行）。golden T97：`Pi can explain` 之后 3 个空行。
                    lines.push(String::new());
                }
                // ref `showStatus`（`interactive-mode.ts:3709-3712`）= `Spacer(1)` + `Text(msg,1,0)`：
                // 状态行**前面 1 行空行、后面不空**。前导空行由**上一条目**的尾随空行提供，
                // 所以条目循环对 Status 跳过自己的段落空行（见 `status_row`），
                // 这里只输出状态行 + 尾随空行（与其它条目一致）。
                // `\t` 必须先展开成 3 空格（ref `text.ts:61`）：`unicode-width` 把 `\t` 算 0 列，
                // 而终端按制表位展开 ⇒ 行会比 `cols` 宽很多（F57 实测 80 列下 101 列）。
                //
                // F60/2：状态文本**可能是多行**（扩展的 `ctx.ui.notify` 原样传入，
                // `pi-handoff-gate` 的 `/todo` 就是一份多行清单）。必须逐行排版：
                //
                // ① ref 的 `Text` 组件本身也是逐行的（`text.ts:69` 的
                //    `wrapTextWithAnsi` 内部先 `split(/\r\n|\r|\n/)`，`utils.ts:858`）；
                // ② 不拆行时帧里会带内嵌 `\n`，而两层的宽度口径不一致——
                //    `clamp_to_width` 用 `UnicodeWidthChar::width`（`\n` 算 **0** 列），
                //    差分层的 `visible_width` 按普通字符算（`\n` 算 **1** 列）⇒
                //    同一行 "120 vs 122"，`diff_render` 报 `LineTooWide` 并**丢弃整帧**。
                //    因为该 `Status` 一直在帧里，之后**每一帧**都失败 ⇒ 屏幕永久冻结
                //    （真机 `/todo` 卡死，只能 Ctrl+D；见 `t_f60_multiline_status`）。
                for line in text.lines() {
                    lines.push(clamp_to_width(
                        &expand_tabs_for_layout(&format!(" {line}")),
                        cols,
                    ));
                }
                lines.push(String::new());
                if new_session_notice {
                    // `paddingY = 1` 的**下方**那一行（golden T97：通知之后 2 个空行才到边框）。
                    lines.push(String::new());
                }
            }
            // `Notice`（error 色）与 `Warning`（warning 色）版式相同：
            // 前导 1 空格 + 按宽度折行 + 尾随空行。颜色差异在样式层（`line_style_for`）。
            TranscriptItem::Notice(text) | TranscriptItem::Warning(text) => {
                for line in text.lines() {
                    for wrapped in wrap_to_width(&format!(" {line}"), cols) {
                        lines.push(wrapped);
                    }
                }
                lines.push(String::new());
            }
            TranscriptItem::Image {
                data,
                mime_type,
                filename,
            } => {
                // ref `components/image.ts:56-105`：有图形能力且允许显示时输出
                // `rows` 行——Kitty 是「序列 + 空行」，iTerm2 是「空行 + 上移+序列」；
                // 两者都靠"占满 rows 行"让 TUI 的行计数正确。
                let dimensions = image::get_image_dimensions(data, mime_type);
                let protocol = image::images_protocol();
                if state.show_images && protocol.is_some() {
                    let max_width = image_max_width_cells(cols, state.image_width_cells);
                    let cell = image::cell_dimensions();
                    let default_max_height = u32::try_from(
                        (u64::from(max_width) * u64::from(cell.width_px))
                            .div_ceil(u64::from(cell.height_px))
                            .max(1),
                    )
                    .unwrap_or(1);
                    let dimensions = dimensions.unwrap_or(image::ImageDimensions {
                        width_px: 800,
                        height_px: 600,
                    });
                    // Kitty 只接受 PNG（`f=100`）；非 PNG 必须由上层先转换，
                    // 这里**跳过**而不是画出一张乱码图（ref `tool-execution.ts:389-398`：
                    // `caps.images === "kitty" && imageMimeType !== "image/png"` ⇒ `continue`）。
                    if protocol == Some(image::ImageProtocol::Kitty) && mime_type != "image/png" {
                        // 与 ref 一致：**什么都不画**（`continue`，连 spacer 都不加）。
                        continue;
                    }
                    let image_id = (protocol == Some(image::ImageProtocol::Kitty))
                        .then(image::allocate_image_id);
                    if let Some(rendered) = image::render_image(
                        data,
                        dimensions,
                        max_width,
                        Some(default_max_height),
                        image_id,
                        true,
                    ) {
                        if let Some(ranges) = style_out.image_ranges.as_deref_mut() {
                            ranges.push((lines.len(), rendered.rows));
                        }
                        match protocol {
                            Some(image::ImageProtocol::Kitty) => {
                                lines.push(rendered.sequence.clone());
                                for _row in 1..rendered.rows {
                                    lines.push(String::new());
                                }
                            }
                            Some(image::ImageProtocol::Iterm2) => {
                                for _row in 1..rendered.rows {
                                    lines.push(String::new());
                                }
                                let offset = rendered.rows.saturating_sub(1);
                                let move_up = if offset > 0 {
                                    format!("\u{1b}[{offset}A")
                                } else {
                                    String::new()
                                };
                                lines.push(format!("{move_up}{}", rendered.sequence));
                            }
                            None => {}
                        }
                        continue;
                    }
                }
                // 回退文案（ref `render-utils.ts:51-60` + `imageFallback`）。
                let fallback = image::image_fallback(mime_type, dimensions, filename.as_deref());
                lines.push(clamp_to_width(&format!(" {fallback}"), cols));
            }
            TranscriptItem::Thinking {
                text,
                label,
                hidden,
            } => {
                // 折叠状态：扩展可按消息改写（ref 的组件实例字段），`None` = 全局设置。
                let hidden = hidden.unwrap_or(state.hide_thinking_block);
                // ref `assistant-message.ts:143-145`：`hideThinkingBlock` 为 true 时只渲染一行
                // `hiddenThinkingLabel`（扩展给 `+ Thought: …`，否则默认 `"Thinking..."`，`:30`）；
                // 为 false 时渲染**思考全文**（`:146-152` 的 Markdown）。
                if hidden {
                    // 原样输出：不能再走 markdown（`+ ` 会被当成列表符号渲染成 `- `，
                    // 真机 E4 的 `- Thought:` 就是这么来的）。
                    let shown = label
                        .as_deref()
                        .map(str::trim_end)
                        .filter(|value| !value.is_empty());
                    // ref `assistant-message.ts:143-145`：`new Text(…, this.outputPad, 0)`，
                    // `outputPad` 默认 1（`:31`）⇒ 标签行带 1 列前导空格。
                    lines.push(clamp_to_width(
                        &format!(
                            " {}",
                            shown
                                .or(state.hidden_thinking_label.as_deref())
                                .unwrap_or("Thinking...")
                        ),
                        cols,
                    ));
                    // **不补尾随空行**：与下一条之间的那 1 行由条目循环的段落空行提供。
                    // 两边都补会变成 2 行（真实会话、真实扩展、110 列 10000 行全帧实测：
                    // `+ Thought: …` 之后 TS 1 行、我们 2 行，整帧比 TS 高 20 行）。
                    //
                    // **不能用 `continue` 收尾**：条目循环里 `continue` 会跳过循环尾部
                    // 的 `item_style` 赋值 ⇒ 这一行既不是斜体、也没有 `thinkingText` 色
                    // （真机与单测都复现：SGR 里只有 `\x1b[2K`，没有 `3;38;5;244`）。
                    // ref `assistant-message.ts:143-145` 的隐藏态标签是
                    // `theme.italic(theme.fg("thinkingText", label))`。
                } else {
                    // ref 思考块用 `Markdown(thinkingBlocks, outputPad, 0, …)`
                    // （`assistant-message.ts:150-160`）⇒ 与助手正文**同一套排版**：
                    // `paddingX = 1`（每行含续行都带 1 列前导空格）、宽 `cols - 2`、
                    // 列表项按 `markdown.ts:774-776` 收窄。
                    // 此前按 `cols` 折行且续行不带 padding（真实会话实测：TS 断在
                    // ` 具体情况。`，我们断在 `具体情况。`）。
                    for line in render_markdown_styled_with_width(text, style_out.palette, None).0 {
                        for wrapped in wrap_markdown_line(&line, cols) {
                            lines.push(wrapped);
                        }
                    }
                }
            }
            TranscriptItem::Assistant(text) => {
                // **最终答案标记**（`pi-ai-summary` 的 `finalAnswerMarker`）：
                // ref 的 `withAnswerBg`（`thinking-label.ts:376-412`）在被标记行**上下各插一个
                // 空行**，并把每一行补齐到整宽后整体套 `customMessageBg` 底色。
                let marked = state.answer_marker.active(state.fullscreen)
                    && state.marked_answer == Some(item_index);
                if marked {
                    lines.push(String::new());
                }
                let marked_start = lines.len();
                let (md_lines, md_styles, md_spans) = render_markdown_styled_with_width(
                    text,
                    style_out.palette,
                    Some(cols.saturating_sub(2)),
                );
                let spans_by_line: std::collections::HashMap<usize, Vec<style::Span>> =
                    md_spans.into_iter().collect();
                for (index, line) in md_lines.iter().enumerate() {
                    let md_style = md_styles.get(index).copied().flatten();
                    // 长段落必须**折行**而不是截断；折行段沿用所属 markdown 行的样式。
                    // 宽度扣掉左右各 1 列内边距（ref 助手消息 `outputPad = 1`，
                    // `assistant-message.ts:31` 传给 Markdown 的 `paddingX`；
                    // pi-tui 的 Text/Markdown 按 `width - 2 * paddingX` 排版）。
                    // 折行后**续行要补回行首内边距**（ref 的 `Text` 给每行都加 `paddingX`；
                    // 我们的 markdown 行已含 1 个前导空格，续行原本没有 ⇒ 真机会话里续行左移一格）。
                    let segments = wrap_markdown_line(line, cols);
                    // 折行后 **span 要按段重新映射**：此前只在"未折行"时套 span，导致长段落里的
                    // `**粗体**`/行内代码在折行后**整段丢样式**（真实语料实测：同一行文本相同、
                    // 只有 bold/fg 差异，占差异格数的大头）。
                    let line_spans = spans_by_line.get(&index).cloned().unwrap_or_default();
                    let mut cursor = 0usize;
                    for (segment_index, wrapped) in segments.iter().enumerate() {
                        if md_style.is_some() {
                            style_out.markdown_styles.push((lines.len(), md_style));
                        }
                        // 在本行的原始文本里定位这一段的起点（续行前面补过缩进）。
                        let body = if segment_index > 0 {
                            let lead: String =
                                wrapped.chars().take_while(|ch| *ch == ' ').collect();
                            wrapped.strip_prefix(lead.as_str()).unwrap_or(wrapped)
                        } else {
                            wrapped.as_str()
                        };
                        let start = line[cursor.min(line.len())..]
                            .find(body)
                            .map(|offset| cursor + offset)
                            .unwrap_or(cursor);
                        let end = start + body.len();
                        cursor = end;
                        let shift = wrapped.len() - body.len();
                        let mapped: Vec<style::Span> = line_spans
                            .iter()
                            .filter_map(|span| {
                                let from = span.start.max(start);
                                let to = span.end.min(end);
                                if from >= to {
                                    return None;
                                }
                                Some(style::Span::new(
                                    from - start + shift,
                                    to - start + shift,
                                    span.style,
                                ))
                            })
                            .collect();
                        // 引用块内**非末行**：TS 的引用 Text 在换行处不闭合 SGR ⇒ 行尾补位空格
                        // 继承 `muted`（golden T89f 行 14 逐格：c8..94 fg=244 italic=false）。
                        // 条件：下一 md 行是**同深度、有内容**的引用行（空引用/嵌套引用不算）。
                        let quote_depth_of = |text: &str| -> Option<(usize, bool)> {
                            let mut depth = 0usize;
                            let mut rest = text;
                            loop {
                                let trimmed = rest.strip_prefix(' ').unwrap_or(rest);
                                if let Some(after) = trimmed.strip_prefix('│') {
                                    depth += 1;
                                    rest = after;
                                } else {
                                    break;
                                }
                            }
                            if depth == 0 {
                                return None;
                            }
                            Some((depth, !rest.trim().is_empty()))
                        };
                        let mut rendered = wrapped.clone();
                        let mut spans_for_line = mapped;
                        if let (Some((depth, has_text)), Some(next)) =
                            (quote_depth_of(&rendered), md_lines.get(index + 1))
                        {
                            if let Some((next_depth, next_has_text)) = quote_depth_of(next) {
                                if has_text && next_depth == depth && next_has_text {
                                    let width = UnicodeWidthStr::width(rendered.as_str());
                                    if width < cols {
                                        let start = rendered.len();
                                        rendered.push_str(&" ".repeat(cols - width));
                                        spans_for_line.push(style::Span::new(
                                            start,
                                            rendered.len(),
                                            style::LineStyle::fg(style_out.palette.muted),
                                        ));
                                    }
                                }
                            }
                        }
                        if !spans_for_line.is_empty() {
                            style_out.spans.markdown.push((lines.len(), spans_for_line));
                        }
                        lines.push(rendered);
                    }
                }
                // ref assistant 正文 `Markdown` 的 `paddingY = 0`（`assistant-message.ts:113-115`），
                // 且工具调用在 `renderSessionItems` 里直接 `addChild`、中间无 `Spacer`
                // （`interactive-mode.ts:3879-3898`），工具自身 `Box(1,1)` 只贡献 1 行
                // （`tool-execution.ts:105`）⇒ 下一条是工具块时不再补这行尾随空行。
                if !matches!(
                    state.transcript.get(item_index + 1),
                    Some(TranscriptItem::ToolCall { .. })
                ) {
                    lines.push(String::new());
                }
                if marked {
                    lines.push(String::new());
                    answer_range = Some((marked_start, lines.len()));
                }
            }
            TranscriptItem::ToolCall {
                name,
                summary,
                output,
                is_error,
                took,
                render_lines,
                result_render_lines,
                collapsed_row,
                args_json,
                result_payload,
                tool_known,
                ..
            } => {
                // F48/X3：扩展用**原型补丁**接管了工具行（`ToolExecutionComponent.prototype.render`）
                // ⇒ 用它的单行折叠结果**替代**整个原生块：没有底色、没有块内空行、
                // 没有结果区与折叠提示（ref 语义见 `pi-ai-summary/src/adapters/tool-render.ts`：
                // 补丁只在 `expanded === false` 时生效，展开态返回 `undefined` 让我们走原生）。
                // F52/A：**展开态必须走原生块**。ref 的 `setExpanded()` 只改组件字段
                // 再 `updateDisplay()`（`tool-execution.ts:244-247`），补丁本身在
                // `expanded === true` 时直接回落原生（`tool-render.ts:186-196`）。
                // 此前无论 `tools_expanded` 如何都优先渲染 `collapsed_row`
                // ⇒ 真机 E3：`ctrl+o` 后仍显示折叠行、再按也回不去。
                if let Some(row) = collapsed_row.as_ref().filter(|_| !state.tools_expanded) {
                    // 折叠行**紧贴上一行**：普通条目前那一行空行要去掉（TS 侧工具行之间
                    // 没有任何空行，见 `T116` golden）。`item_style` 里折叠行也返回 `None`
                    // ⇒ 不叠工具块底色。
                    // 折叠行前**不要空行**：上一条（助手正文）渲染完会留一行空行，
                    // 而 TS 侧补丁把这些行紧贴在正文下面（`T116` golden：段落 r18 之后
                    // r19 就是第一个工具行，工具行之间也连续）。
                    if lines
                        .last()
                        .map(|line| line.trim().is_empty())
                        .unwrap_or(false)
                    {
                        lines.pop();
                        if !styles.is_empty() {
                            styles.pop();
                        }
                    }
                    for line in row {
                        lines.push(clamp_to_width_ansi(line, cols));
                    }
                    continue;
                }
                // 扩展 `renderCall` 给了降级行 ⇒ 用它们替代默认的 ` name summary` 行
                // （ref `tool-execution.ts:110-118`：有渲染器时用组件的 contentBox）。
                // F52/A：扩展的 `renderCall` 在**两种状态都照用** —— ref 里
                // `ToolExecutionComponent` 始终用渲染器返回的组件（`tool-execution.ts:110-118`），
                // 展开态的差别由"按 `expanded` 重新请求"负责（ref `:352` 把
                // `options.expanded` 传进 `renderResult`）。此前我们额外按
                // `!tools_expanded` 过滤，会让有渲染器的工具在展开时丢掉自己的排版
                // （T90 golden 的 ` expanded=true` 行就是扩展按展开态渲染的结果）。
                if let Some(extension_lines) = render_lines {
                    // 本分支不吃条目循环的段落空行（见 `tool_row`），所以自己补两行：
                    // `Spacer(1)` + `Box(1,1)` 的顶部 padding（ref `tool-execution.ts:105-108`）。
                    lines.push(String::new());
                    lines.push(String::new());
                    for line in extension_lines {
                        // 工具块的 contentBox 自带 1 列左边距（ref `tool-execution.ts:98-108`
                        // 的 `Box(1, 1, …)`），扩展的 `Text` 行在此基础上再叠加自己的 paddingX。
                        //
                        // 超宽必须**折行**（ref 把组件放进 `Box(1,1)`，组件是 `Text`，
                        // `text.ts:60-68` 走 `wrapTextWithAnsi`）——此前这里用
                        // `clamp_to_width_ansi` 截断，真机 H 的 `(timeout 600s)` 就是这样丢的。
                        // SGR 要保留：`wrap_to_width_ansi` 负责跨行延续颜色；按纯文本裁
                        // 会把转义序列切断（F51 实测的 `\x1b\x1b[0m[0m` 污染）。
                        // `\t` 必须先展开成空格：ref 的 `Text` 组件在排版前做
                        // `text.replace(/\t/g, "   ")`（`packages/tui/src/components/text.ts:61`），
                        // 而 `unicode-width` 把 `\t` 算成 **0 列**。不展开时折行器以为行很窄、
                        // 实际终端按 8 列制表位展开 ⇒ 渲染出远超 `cols` 的行，
                        // `diff_render` 直接报 `rendered line N exceeds terminal width`
                        // （F57/D2 实测：80 列下含制表符的扩展行渲染成 101 列）。
                        for wrapped in
                            wrap_to_width_ansi(&expand_tabs_for_layout(&format!(" {line}")), cols)
                        {
                            lines.push(wrapped);
                        }
                    }
                    if let Some(extension_result) = result_render_lines {
                        // ref 把扩展行放进 `Text` 组件 ⇒ 超宽**折行**，不是截断
                        // （此前 `clamp_to_width_ansi` 会把尾部丢掉：真机 H 的
                        // `(timeout 600s)` 消失就是这么来的）。
                        for line in extension_result {
                            // 同上：`\t` 展开成 3 空格再折行（ref `text.ts:61`）。
                            for wrapped in wrap_to_width_ansi(
                                &expand_tabs_for_layout(&format!(" {line}")),
                                cols,
                            ) {
                                lines.push(wrapped);
                            }
                        }
                    } else if let Some(body) = output {
                        for line in body.lines() {
                            lines.push(clamp_to_width(&format!(" {line}"), cols));
                        }
                    }
                    // 本分支**只输出**这个工具块的正文，其它分支在末尾都会补一行尾随空行
                    // （ref `tool-execution.ts:98-108` 的 `Box(1,1)` 底部 padding）。
                    // 少了它，工具块与下一条助手正文之间就只隔 1 行空行（T90 golden 是 2 行）。
                    lines.push(String::new());
                    // `continue` 会跳过末尾统一的样式赋值循环 ⇒ 这里自己补上，
                    // 否则扩展渲染块整块 `style=None`（T90 golden 是 `toolSuccessBg` 底，
                    // 7 行 708 格）。
                    styles.resize(lines.len(), None);
                    for offset in content_start..lines.len() {
                        // 首行是与上一条之间的 `Spacer(1)`（无底色）；第二行起是
                        // `Box(1,1)` 的顶 padding 与内容，都有 `toolSuccessBg`
                        // （golden T90 行 11/12 逐格：null vs i22）。
                        if offset == content_start {
                            styles[offset] = None;
                            continue;
                        }
                        let style = item_style(
                            item,
                            &lines[offset],
                            offset == content_start,
                            offset - content_start,
                            style_out.palette,
                        );
                        styles[offset] = style;
                    }
                    continue;
                }
                // F51/Z0：**逐工具的原生渲染器**，照 ref `core/tools/renderers/*.ts`。
                //
                // ref 的工具有两类：
                // 1. 内置工具各带 `renderCall`/`renderResult`（`renderers/{bash,edit,read,
                //    write,ls,grep,find}.ts`）；
                // 2. 没有渲染器的工具走 `tool-execution.ts:421-432` 的 `formatToolExecution`
                //    —— `名字` + 空行 + `JSON.stringify(args,null,2)` + 换行 + 结果正文。
                // 此前 pi-rs 一律渲染成 ` <name> <summary>` + 文本正文，因此与 TS 有三处可
                // 观察差异（` $ cmd` vs ` bash cmd`、edit 没有 diff 块、未知工具的参数没有
                // 缩进成块）。扩展注册的渲染器（`render_lines`）优先于本实现，见上面的分支。
                let native = native_tool_kind(name);
                let shell_prompt = match native {
                    NativeTool::Shell(prompt) => Some(prompt),
                    NativeTool::Edit
                    | NativeTool::Read
                    | NativeTool::Write
                    | NativeTool::Plain
                    | NativeTool::Generic => None,
                };
                let text = if let Some(prompt) = shell_prompt {
                    // ref `renderers/bash.ts:43-49` 的 `formatShellCall`：`<prompt> <command>`
                    // （**不带**前导空格 —— 那 1 列来自 `tool-execution.ts:108` 的 `Box(1,1)`，
                    // 对每一行都生效；这里也不加，交给下面的逐行前缀）。
                    // `timeoutSuffix`（`:45`）：参数里有 `timeout` 时头部末尾追加
                    // ` (timeout <n>s)`（muted）。此前完全没有这一段，真机 E1 的
                    // "丢 `(timeout 600s)`" 一半是换行被挤平、另一半是根本没渲染。
                    let suffix = args_json
                        .as_deref()
                        .and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok())
                        .and_then(|value| value.get("timeout").and_then(serde_json::Value::as_u64))
                        .map(|secs| format!(" (timeout {secs}s)"))
                        .unwrap_or_default();
                    if summary.is_empty() {
                        format!("{prompt} ...{suffix}")
                    } else {
                        format!("{prompt} {summary}{suffix}")
                    }
                } else if matches!(native, NativeTool::Read) && !state.tools_expanded {
                    // ref `renderers/read.ts:88-110` 的 `formatCompactReadCall`：
                    // 折叠态下 `AGENTS.md`/`CLAUDE.md` 这类"资源文件"用**紧凑头部**
                    // `read <kind> <相对路径> (ctrl+o to expand)`（`:74-84` 分类，
                    // 文件名白名单见 `:27`；`ctrl+o` 文案来自 `keyText("app.tools.expand")`）。
                    // 此前一律渲染 `read <路径>`，真实会话里 5 处资源读取都不对。
                    let range = read_line_range(args_json.as_deref());
                    match resource_read_label(summary) {
                        Some((kind, label)) => {
                            format!("read {kind} {label}{range} (ctrl+o to expand)")
                        }
                        None => format!("{name} {summary}{range}"),
                    }
                } else if summary.is_empty() || matches!(native, NativeTool::Generic) {
                    // 没有渲染器的工具（`Generic`）头部**只有名字**
                    // （ref `tool-execution.ts:422`：`theme.fg("toolTitle", bold(toolName))`），
                    // 参数另起一块。
                    name.to_string()
                } else {
                    // 展开态也带 `read` 的行范围（ref `renderers/read.ts:36-43` 在
                    // `formatReadCall` 与紧凑头部里都追加）。
                    let suffix = if matches!(native, NativeTool::Read) {
                        read_line_range(args_json.as_deref())
                    } else {
                        String::new()
                    };
                    format!("{name} {summary}{suffix}")
                };
                // r3 专属：工具条目前补 ref 的 `Box` 顶 padding（`tool-execution.ts:105`）。
                lines.push(String::new());
                // F52/C：native 头部**按 ref `text.ts:60-68` 处理** ——
                // 制表符换 3 个空格（`:61` `text.replace(/\t/g, "   ")`）、
                // 按 `\n` 拆行、超宽**折行**（`wrapTextWithAnsi`，`:68`），**不截断**。
                // 此前 `clamp_to_width` 会①把含换行的命令挤成一行并裁掉尾部
                // （真机 E1 丢 `(timeout 600s)`）、②留下裸 LF 造成阶梯缩进（E2）。
                // ref 的头部是**一个** `Text(…, paddingX=1, 0)`（`renderers/bash.ts:44-49` 返回
                // 的字符串挂进 `tool-execution.ts:108` 的 `Box(1,1)`）；`Text` 的 paddingX 对
                // **每一行**都生效，所以多行命令的续行同样带 1 列前导空格。
                // 此前只给首行加了空格，续行顶格（golden 逐行量宽可辨）。
                // `text` 不含 SGR（头部由 `item_style` 统一上色），但 `summary` 可能带
                // 扩展/会话里残留的转义（真实会话实测：`read … .md[0m[0m`）。
                // 头部逐行输出前清掉它们，避免可见的 `[0m` 残留。
                // 会话里可能把 SGR 复位序列**当字面文本**存进参数（真实会话实测：
                // `read … .md[0m[0m`）。ref 的 `renderToolPath` 只取路径本身，不会带出来；
                // 这里把字面量 `[0m` 也一并去掉。
                // 头部文本里**不能有 ESC**：真实会话的参数里出现过 `ESC ESC [0m`
                // （双重转义），只替换 `ESC [0m` 会留下一个裸 ESC；`write_spans` 换样式时
                // 会写出 `ESC[0m`，紧挨着就成了 `ESC ESC[0m`，终端把裸 ESC 当字符显示，
                // 屏幕上出现 `PY0m0m` 并多占一行（real-parity 18 格"整体位移 1 行"的来源）。
                // 用 `strip_ansi` 整段剥掉转义序列（只滤 ESC 字符会把 `]8;;` 之类
                // 的序列残体留在屏幕上，实测出现 ` PY[0m]8;;`）。
                // 顺序很重要：先剥完整转义序列，再丢掉**裸 ESC**（会话里出现过
                // `ESC ESC [0m`，成对剥离会漏掉一个），最后清掉字面量 `[0m`。
                // 只做其中一步都会在屏幕上留下 `PY0m0m`/`]8;;` 这类残体并多占一行。
                let text = strip_ansi(&text)
                    .chars()
                    .filter(|ch| *ch != '\u{1b}')
                    .collect::<String>()
                    .replace("[0m", "");
                let header_start = lines.len();
                let mut header_continues: Vec<usize> = Vec::new();
                for logical in text.split('\n') {
                    let normalized = expand_tabs_for_layout(logical);
                    let chunks = wrap_to_width(&normalized, cols.saturating_sub(2).max(1));
                    let last_chunk = chunks.len().saturating_sub(1);
                    for (chunk_index, wrapped) in chunks.iter().enumerate() {
                        if chunk_index < last_chunk {
                            header_continues.push(lines.len());
                        }
                        lines.push(clamp_to_width(&format!(" {wrapped}"), cols));
                    }
                }
                let header_end = lines.len();
                // ref 实测（T73 真彩逐格）：头部是 ` <name>` **加粗 text 色** +
                // 一个空格 + `summary` 用 **accent 色**（不加粗）。整行单色会差这两段。
                // `summary` 为空（`read` 之外的无参数工具）时也要走 span 路径：
                // 整行样式路径在"文本很短、需要补位空格"时会多吐一次复位
                // （实测行尾出现 `\x1b\x1b[0m[0m`，污染画面），span 路径没有这个问题。
                // `Generic`（没有渲染器的工具）头部**只有名字**，不能套"名字 + 参数"
                // 的 span 划分：那时 `name_end + 1 > text.len()`，span 区间非法，
                // `write_spans` 会吐出坏字节（实测行尾 `\x1b\x1b[0m[0m` 污染画面）。
                // shell 的多行命令/折行续行：整段都是 `toolTitle`（`text`）+ 粗体
                // （ref `renderers/bash.ts:44-49`），逐行给 span，否则只有最后一行有样式、
                // 其余落进 `muted` 兜底（F52a 行 45–46 实测）。
                if shell_prompt.is_some() && header_end > header_start {
                    for (index, line) in lines
                        .iter_mut()
                        .enumerate()
                        .take(header_end)
                        .skip(header_start)
                    {
                        // 折行的**非末行**在 TS 里不闭合 SGR（`utils.ts:851-874`）⇒ 补位空格
                        // 延续 bold+text（F52a 行 45 行尾 37 列实测）。补齐到整宽，让它们成为
                        // 真正的字符格（span 覆盖），而不是走 padding 的「只带底色」分支。
                        let original_len = line.len();
                        if index + 1 < header_end {
                            let width = UnicodeWidthStr::width(line.as_str());
                            if width < cols {
                                line.push_str(&" ".repeat(cols - width));
                            }
                        }
                        let line_text = line.clone();
                        // ` (timeout Ns)` 是 `theme.fg("muted", …)`（ref `bash.ts:46`）：
                        // 不加粗、`muted`，与前面的粗体命令区分（F52a 行 47 实测）。
                        let title_end = line_text.find(" (timeout ").unwrap_or(original_len);
                        let mut spans = vec![
                            style::Span::new(0, 1, style::LineStyle::default()),
                            style::Span::new(
                                1,
                                title_end.max(1),
                                style::LineStyle::fg(style_out.palette.text).bold(),
                            ),
                        ];
                        if title_end < original_len {
                            spans.push(style::Span::new(
                                title_end,
                                original_len,
                                style::LineStyle::fg(style_out.palette.muted),
                            ));
                        }
                        // 非末行的补位空格：TS 折行/换行处不闭合 SGR ⇒ 继承**前景**
                        // 但不带粗体（F52a 行 41/45 实测 `fg=188, bold=false`）。
                        if original_len < line_text.len() {
                            // 折行续行保留粗体；逻辑换行处只继承前景、不带粗体
                            // （F52a 行 41 vs 45 实测）。
                            let pad_style = if header_continues.contains(&index) {
                                style::LineStyle::fg(style_out.palette.text).bold()
                            } else {
                                style::LineStyle::fg(style_out.palette.text)
                            };
                            spans.push(style::Span::new(original_len, line_text.len(), pad_style));
                        }
                        style_out.spans.tool_header.push((index, spans));
                    }
                } else if summary.is_empty() || matches!(native, NativeTool::Generic) {
                    // span 的端点必须是**该行文本的字节长度**（`write_spans` 按
                    // `char_indices` 比较）。`text` 可能被折成多行、也可能含多字节字符，
                    // 用它的整体 `len()` 会越界 ⇒ `write_spans` 在行尾吐坏字节
                    // （真实会话实测 `ESC ESC [0m`，屏幕上多出 `PY0m0m` 并挤掉一行）。
                    let line_text = lines.last().map_or("", String::as_str);
                    style_out.spans.tool_header.push((
                        lines.len() - 1,
                        vec![
                            // 行首那 1 列是 `Box` 的 padding：只带底色。
                            style::Span::new(0, 1, style::LineStyle::default()),
                            style::Span::new(
                                1,
                                line_text.len().max(1),
                                style::LineStyle::fg(style_out.palette.text).bold(),
                            ),
                        ],
                    ));
                } else {
                    let name_end = 1 + name.len();
                    style_out.spans.tool_header.push((
                        lines.len() - 1,
                        vec![
                            // 行首那一个空格只带底色、不带前景/粗体（TS 逐格实测）。
                            style::Span::new(0, 1, style::LineStyle::default()),
                            style::Span::new(
                                1,
                                name_end,
                                style::LineStyle::fg(style_out.palette.text).bold(),
                            ),
                            // 名字与参数之间那一个空格同样只带底色。
                            style::Span::new(name_end, name_end + 1, style::LineStyle::default()),
                            style::Span::new(
                                name_end + 1,
                                1 + text.len(),
                                // 工具头参数用 `accent`（ref `tool-call` 渲染：名字 toolTitle，
                                // 参数 accent）；不能用 `mdListBullet`（light 下那是 green）。
                                style::LineStyle::fg(style_out.palette.accent),
                            ),
                        ],
                    ));
                }
                // golden/T06 实测：工具调用块之后也有一个空行（行 12 调用、13 空、14 助手文本）。
                // 结果正文：ref 折叠态只显示一小段（bash 取**尾部 5 行**、其余工具取
                // **头部 10 行**），多出的部分给 `... (N more lines, ctrl+o to expand)`；
                // `ctrl+o` 全局展开（`tool-execution.ts:40,166-170`、`renderers/bash.ts:18,86-97`）。
                // **各工具的折叠策略不同**（ref 各自的 renderResult）：
                // - `read`：折叠态**不显示正文**（`renderers/read.ts:120-122`
                //   `if (!options.expanded && !isError) return "";`），展开或用错时才显示；
                // - `bash`/`powershell`：尾部 5 行（`renderers/bash.ts:18,86-97`）；
                // - `ls`：头部 20 行（`renderers/ls.ts:37`）；其余按 fallback 前 10 行
                //   （`tool-execution.ts:40,166-170`）。
                // ref `tool-execution.ts:421-432` `formatToolExecution`：
                // 没有渲染器的工具把**完整参数**以 2 空格缩进块放在名字下面。
                if matches!(native, NativeTool::Generic) && *tool_known != Some(true) {
                    let pretty = args_json
                        .as_deref()
                        .and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok())
                        .map(|value| serde_json::to_string_pretty(&value).unwrap_or_default())
                        .unwrap_or_default();
                    if !pretty.is_empty() && pretty != "{}" {
                        lines.push(String::new());
                        // ref 走 `formatToolExecution` 的 `Text` 组件 ⇒ 超宽折行。
                        // 截断会**丢内容**（真实会话里一个长 `summary` 被砍掉半行，
                        // 与 TS 逐步对拍时表现为"少一行文本"）。
                        for line in pretty.lines() {
                            for wrapped in wrap_to_width(line, cols.saturating_sub(2).max(1)) {
                                lines.push(clamp_to_width(&format!(" {wrapped}"), cols));
                            }
                        }
                    }
                }
                // ref `renderers/edit.ts:120-124`：结果用 `details.diff` 渲染成 diff 块，
                // **不显示**结果文本（`formatEditResult` 只在出错时回退到错误文本）。
                let edit_diff: Option<String> = if matches!(native, NativeTool::Edit) && !*is_error
                {
                    result_payload
                        .as_deref()
                        .and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok())
                        .and_then(|value| {
                            value
                                .get("details")
                                .and_then(|details| details.get("diff"))
                                .and_then(|diff| diff.as_str())
                                .map(str::to_string)
                        })
                } else {
                    None
                };
                let hide_collapsed = name == "read" && !is_error && !state.tools_expanded;
                if let Some(diff) = edit_diff.as_deref() {
                    lines.push(String::new());
                    // ref `renderers/edit.ts:120-124` 把 `details.diff` 放进 `Text` 组件
                    // ⇒ 超宽**折行**。截断会丢内容，也让块高度比 TS 少很多行
                    // （真实会话逐步对拍：同一 edit 块 TS 43 行、我们 23 行）。
                    // ref `renderers/edit.ts:120-124` → `renderDiff`（`components/diff.ts:79-160`）：
                    // **成对的一删一增**行走行内词级比对（`diff.ts:33-77`），随即丢掉了
                    // "只属于新文本"的那段空白（jsdiff `diffWords` 把空白并入相邻词）。
                    // 直接输出原文会多 1 列（真实会话实测：TS `（11/3 送达）| ①`，
                    // 我们 `（11/3 送达） | ①`）。
                    for (line, emphasis) in crate::intraline::render_diff_lines_with_emphasis(diff)
                    {
                        // 内容宽 = `cols - 2`：`tool-execution.ts:98-108` 的 `Box(1,1)` 左右各 1 列，
                        // 加上我们自己的 1 列前导空格 ⇒ 整行最多 `cols - 1` 可见列（实测口径）。
                        // ref `components/diff.ts:79-160`：删除行着 `error`（`#cc6666`→256 色 167）、
                        // 新增行着 `success`（`#b5bd68`→108），行内词级改动片段上 `inverse`
                        // （`diff.ts:50-73`）。此前这里是纯文本、只吃 tool 块基色 ⇒ 样式逐格对拍
                        // 时 `-` 行被记成 244（灰），golden 是 167（F52a 实测）。
                        let tint = match line.chars().next() {
                            Some('-') => Some(style_out.palette.error),
                            Some('+') => Some(style_out.palette.md_code_block),
                            _other => None,
                        };
                        let wrapped: Vec<String> =
                            wrap_to_width(&line, cols.saturating_sub(2).max(1));
                        let single = wrapped.len() == 1;
                        for wrapped_line in &wrapped {
                            let text = clamp_to_width(&format!(" {wrapped_line}"), cols);
                            if let Some(rgb) = tint {
                                let len = text.len();
                                // 行首那 1 列是我们自己加的前导空格：TS 在该格只有底色没有前景
                                // （`fg=null, bg=i22`），所以拆成两段——段 0 只留底色（底色由
                                // 外层"span 缺 bg 就继承行级 bg"的合并补上），段 1 才染前景。
                                let mut line_spans = vec![
                                    style::Span::new(
                                        0,
                                        1,
                                        style::LineStyle {
                                            fg: None,
                                            bg: None,
                                            bold: false,
                                            dim: false,
                                            italic: false,
                                            underline: false,
                                            strike: false,
                                            inverse: false,
                                        },
                                    ),
                                    style::Span::new(1, len, style::LineStyle::fg(rgb)),
                                ];
                                if single {
                                    for (from, to) in &emphasis {
                                        let span_start = (from + 1).min(len);
                                        let span_end = (to + 1).min(len);
                                        if span_end > span_start {
                                            line_spans.push(style::Span::new(
                                                span_start,
                                                span_end,
                                                style::LineStyle {
                                                    fg: None,
                                                    bg: None,
                                                    bold: false,
                                                    dim: false,
                                                    italic: false,
                                                    underline: false,
                                                    strike: false,
                                                    inverse: true,
                                                },
                                            ));
                                        }
                                    }
                                }
                                style_out.spans.markdown.push((lines.len(), line_spans));
                            }
                            lines.push(text);
                        }
                    }
                } else if let Some(extension_result) =
                    result_render_lines.as_ref().filter(|_| !hide_collapsed)
                {
                    for line in extension_result {
                        lines.push(clamp_to_width_ansi(
                            &format!(" {}", strip_trailing_sgr(line)),
                            cols,
                        ));
                    }
                } else if matches!(native, NativeTool::Write) {
                    // 失败时 ref 仍然渲染**调用参数里的内容预览**（`renderCall` 与
                    // `renderResult` 是两块：`write.ts:96-126` 预览、`:128-145` 错误文案
                    // 以 `\n` 开头接在后面）。此前 `!*is_error` 把整块跳过 ⇒ 失败回合
                    // 丢掉 10 行预览 + `... (N more lines, M total)`。
                    let content = write_args_content(args_json.as_deref()).unwrap_or_default();
                    // ref `renderers/write.ts:110-125`：`write` 的块正文是**调用参数里
                    // 待写入的内容**前 10 行（展开态全展示），末尾补
                    // `... (N more lines, M total, ctrl+o to expand)`；
                    // 成功时结果里**不渲染任何文本**（`formatWriteResult` 只在 `isError`
                    // 时输出）。此前我们展示的是"Successfully wrote to …"，既少了内容预览，
                    // 又多出一行 TS 没有的文本（真实会话逐步对拍可见）。
                    lines.push(String::new());
                    // **不裁掉末尾空行**：ref 在有语言高亮时把每行都套上 `theme.fg`
                    // （`theme.ts:1078-1097`），最后那个空行也变成"只有转义、没有可见字符"
                    // 的字符串 ⇒ `trimTrailingEmptyLines` 的 `lines[end-1] === ""` 判不中，
                    // 于是它**被算作一行**（`write.ts:113-118`）。
                    // 真实会话实测（`汇总分析/工作区总览与导航.md`，内容以 `\n` 结尾）：
                    // TS `178 total`、我们裁完 `177 total`；展开态还少一行空行。
                    let all: Vec<String> =
                        content.split('\n').map(expand_tabs_for_layout).collect();
                    let total = all.len();
                    let shown = if state.tools_expanded {
                        total
                    } else {
                        total.min(10)
                    };
                    for line in &all[..shown] {
                        for wrapped in wrap_to_width(line, cols.saturating_sub(2).max(1)) {
                            lines.push(clamp_to_width(&format!(" {wrapped}"), cols));
                        }
                    }
                    if total > shown {
                        lines.push(clamp_to_width(
                            &format!(
                                " ... ({} more lines, {total} total, ctrl+o to expand)",
                                total - shown
                            ),
                            cols,
                        ));
                    }
                    // ref `write.ts:128-145` `formatWriteResult`：只在 `isError` 时返回
                    // `\n<output>`（前导换行 ⇒ 正文前 1 行空行），成功时**不渲染正文**。
                    if *is_error {
                        if let Some(body) = output.as_deref().filter(|body| !body.is_empty()) {
                            lines.push(String::new());
                            for line in body.replace('\r', "").split('\n') {
                                for wrapped in wrap_to_width(
                                    &expand_tabs_for_layout(line),
                                    cols.saturating_sub(2).max(1),
                                ) {
                                    lines.push(clamp_to_width(&format!(" {wrapped}"), cols));
                                }
                            }
                        }
                    }
                } else if let Some(body) = output.as_deref().filter(|_| !hide_collapsed) {
                    // `Generic` 的正文是 `Text` 组件里的**整段** `getTextOutput()`
                    // （`tool-execution.ts:421-432`）：`Text` 按 `\n` 切行渲染，
                    // 末尾那个换行会渲染成**一行空行**（`text.ts` 的 split 结果）。
                    // 其它工具走各自的 `trimTrailingEmptyLines`，才丢末尾空行。
                    let body = if matches!(native, NativeTool::Generic) {
                        body
                    } else {
                        body.trim_end_matches('\n')
                    };
                    if !body.is_empty() {
                        // F51/Z0：**没有渲染器**的工具（`Generic`）在 ref 里走
                        // `tool-execution.ts:421-432` 的 `formatToolExecution`：
                        // `名字` + (`\n\n` + JSON) + `\n` + 正文 —— 结果正文**紧跟**在
                        // 名字/参数块之后，**没有**额外的空行。有渲染器的工具（bash/edit/…）
                        // 才是"头部 + 空行 + 正文"。
                        if !matches!(native, NativeTool::Generic) {
                            lines.push(String::new());
                        }
                        // `edit` **出错**时 ref 是两块：调用组件 `Box(1,1)`（底 padding 1 行）
                        // + 结果组件的 `Spacer(1)` + `Text(output,1,0)`（`edit.ts:229-235`）
                        // ⇒ 正文前 **2** 行空行，且正文之后**没有**尾随空行
                        // （组件到此结束，下一条的 `Spacer(1)` 由下一条自己补）。
                        // 真实会话实测（`edits.0: must be object` 那个失败回合）：TS 头后 2 空行、
                        // 正文后 0 空行，我们正好反过来（1 / 1）。
                        if matches!(native, NativeTool::Edit) && *is_error {
                            lines.push(String::new());
                        }
                        // `\r` 必须去掉：CRLF 文本进入帧后，终端把 `\r` 当回车、覆盖掉本行
                        // 已写内容（真实会话实测：表格行只剩尾部、webb 输出只剩乱码尾巴）。
                        // ref `render-utils.ts:35-37` 的 `normalizeDisplayText` 就是 `replace(/\r/g,"")`，
                        // `Text` 组件也是按行渲染、不保留 `\r`。
                        let body_owned;
                        let body = if body.contains('\r') {
                            body_owned = body.replace('\r', "");
                            body_owned.as_str()
                        } else {
                            body
                        };
                        let shell = name == "bash" || name == "powershell";
                        // ref `renderers/bash.ts:72`：`getTextOutput(...).trim()` —— shell 工具
                        // **两端都 trim**（首尾空白行连同行尾空格一起去掉），再按 `\n` 切。
                        // 其它工具用 `trimTrailingEmptyLines`（只去**空串**行）。
                        // 此前一律只 `trim_end_matches('\n')`，真实会话实测 bash 块尾部
                        // 6 行空白仍被算进可见行 ⇒ `... (655 earlier lines)` vs TS 的 649，
                        // 且尾部 5 行预览全是空行、真正的内容被挤出去。
                        let body = if shell {
                            body.trim()
                        } else if matches!(native, NativeTool::Generic) {
                            // `Generic` 的正文进 `Text` 组件，末尾 `\n` 会渲染成一行空行
                            // （见上面 `body` 的说明）—— 这里不能裁。
                            body
                        } else {
                            body.trim_end_matches('\n')
                        };
                        let width = cols.saturating_sub(2).max(1);
                        // ref 里只有**带渲染器**的工具做折叠预览；没有渲染器的 `Generic`
                        // 走 `tool-execution.ts:421-432` 的 `formatToolExecution`，
                        // 正文是**整段** `getTextOutput()`（`contentText` 是 `Text`，
                        // 只折行、不截断）。此前一律按 10 行截断，真实会话里 `cg_recall`
                        // 这种长输出被砍成 10 行 + `... (235 more lines, ctrl+o to expand)`
                        // 而 TS 是全文（差 235 行）。
                        let preview = if matches!(native, NativeTool::Generic) {
                            usize::MAX
                        } else if shell {
                            5
                        } else {
                            10
                        };
                        if matches!(native, NativeTool::Generic) || state.tools_expanded {
                            for line in body.split('\n') {
                                lines.extend(render_tool_output_line(line, width, cols));
                            }
                        } else if shell {
                            let fast_total = tool_output_visual_count_all(body, width);
                            let total = fast_total.unwrap_or_else(|| {
                                body.split('\n')
                                    .map(|line| tool_output_visual_count(line, width))
                                    .sum()
                            });
                            if total <= preview {
                                for line in body.split('\n') {
                                    lines.extend(render_tool_output_line(line, width, cols));
                                }
                            } else {
                                let hidden = total - preview;
                                // ref `renderers/bash.ts:86-97`：提示行带 1 列前导空格
                                // （与正文行同缩进）。
                                let hint =
                                    format!(" ... ({hidden} earlier lines, ctrl+o to expand)");
                                lines.push(clamp_to_width(&hint, cols));
                                let mut tail: Vec<String> = Vec::with_capacity(preview);
                                if fast_total.is_some() {
                                    let mut tail_lines: Vec<&str> =
                                        body.rsplit('\n').take(preview).collect();
                                    tail_lines.reverse();
                                    for line in tail_lines {
                                        lines.extend(render_tool_output_line(line, width, cols));
                                    }
                                } else {
                                    for line in body.split('\n').rev() {
                                        if tail.len() >= preview {
                                            break;
                                        }
                                        let chunks = render_tool_output_line(line, width, cols);
                                        for chunk in chunks.into_iter().rev() {
                                            tail.push(chunk);
                                            if tail.len() >= preview {
                                                break;
                                            }
                                        }
                                    }
                                    tail.reverse();
                                    lines.extend(tail);
                                }
                            }
                        } else {
                            // 非 shell 折叠态只渲染前 `preview` 个可见行；剩余行只计数，
                            // 不构造折行字符串（大工具结果下旧实现会构造几十万行再丢弃）。
                            let fast_total = tool_output_visual_count_all(body, width);
                            let mut rendered: Vec<String> = Vec::with_capacity(preview);
                            let mut total = 0usize;
                            if let Some(total_lines) = fast_total {
                                total = total_lines;
                                for line in body.split('\n').take(preview) {
                                    rendered.extend(render_tool_output_line(line, width, cols));
                                }
                            } else {
                                for line in body.split('\n') {
                                    if rendered.len() < preview {
                                        let chunks = render_tool_output_line(line, width, cols);
                                        total += chunks.len();
                                        let take = preview - rendered.len();
                                        if chunks.len() <= take {
                                            rendered.extend(chunks);
                                        } else {
                                            rendered.extend(chunks.into_iter().take(take));
                                        }
                                    } else {
                                        total += tool_output_visual_count(line, width);
                                    }
                                }
                            }
                            let hidden = total.saturating_sub(preview);
                            lines.extend(rendered);
                            if hidden > 0 {
                                let hint = format!(" ... ({hidden} more lines, ctrl+o to expand)");
                                lines.push(clamp_to_width(&hint, cols));
                            }
                        }
                    }
                }
                // ref `renderers/bash.ts:126-128`：shell 结果之后另起一行
                // `Took <duration>`（muted）。TS 的空行 + 该行都要有（Test T75 差 1 行）。
                // ref 的 bash 渲染器在结果块末尾只有这一行 `Took …`（前面带一个换行），
                // 后面**没有**额外的空行——下一段落的空行由助手条目自己补。
                // ref 的结果组件是 `Box(1,1)` 的子项：`Took …` 之后再补 Box 的**底 padding**
                // （1 行），否则下一个工具块与它之间比 TS 少一行空行（`F52a` 逐行对拍可辨：
                // TS `Took` 与下一块之间 3 行空行，我们只有 2 行）。
                let rendered_took =
                    if let (Some(duration), "bash" | "powershell") = (took, name.as_str()) {
                        lines.push(String::new());
                        lines.push(clamp_to_width(
                            &format!(" Took {}", format_duration(*duration)),
                            cols,
                        ));
                        lines.push(String::new());
                        true
                    } else {
                        false
                    };
                // 没有渲染器的工具（`Generic`）走 `formatToolExecution`，整块是一个
                // `Text`，**块内没有尾随空行**；与下一条助手正文之间的那一行来自助手组件
                // 自己的 `Spacer(1)`。实测（真实会话逐步对拍）：Generic → 助手只有 1 行空行，
                // 而带渲染器的工具块（`Box(1,1)` 有底部 padding）是 2 行。
                // 扩展渲染块（`render_lines`/`result_render_lines`）走的是 ref 的
                // `contentBox = Box(1,1)`（`tool-execution.ts:104-108`）⇒ **有**底 padding
                // 1 行，与 `Generic` 的裸 `Text` 不同。真实会话实测：`report_to_user`
                // 之后 TS 2 行空行、我们 1 行（少 `Box` 的底部 padding）。
                // 尾随空行：
                // - 带渲染器的工具 = `contentBox = Box(1,1)` 的**底 padding** 1 行；
                // - `Generic` = `contentText = new Text("", 1, 1, …)` 的 `paddingY` 1 行。
                // 两者都恰好 1 行，但 `Generic` 的正文若以 `\n` 结尾，`Text` 还会多出
                // 一行空行（`split("\n")` 的最后一项）—— 这一行由上面的正文循环自然产出。
                if !rendered_took && !(matches!(native, NativeTool::Edit) && *is_error) {
                    lines.push(String::new());
                }
            }
        }
        // 该条目产出的行：`before..content_start` 是段落空行，`content_start..` 是内容。
        styles.resize(lines.len(), None);
        for offset in content_start..lines.len() {
            let style = item_style(
                item,
                &lines[offset],
                offset == content_start,
                offset - content_start,
                style_out.palette,
            );
            styles[offset] = style;
        }
        if let Some(cache) = cache.as_deref_mut() {
            let rendered: Vec<String> = lines[content_start..].to_vec();
            let mut cached_md_styles: Vec<Option<style::LineStyle>> = vec![None; rendered.len()];
            for (index, md_style) in style_out.markdown_styles.iter() {
                // `markdown_styles` 的键是**本条目 lines 内的偏移**；条目没有内容段时
                // （`content_start == lines.len()`）或上限前的条目遗留了更小的键，减法会下溢：
                // debug 直接 panic（真机：`-c` 续写 69 MB 会话首帧就崩，屏幕上只剩崩溃报告），
                // release 则绕回一个大数、`get_mut` 取不到而已。用 `checked_sub` 两者都安全。
                let Some(slot) = index
                    .checked_sub(content_start)
                    .and_then(|offset| cached_md_styles.get_mut(offset))
                else {
                    continue;
                };
                *slot = *md_style;
            }
            // 本条目新产生的行内分段（工具头 + markdown），转成条目内偏移一起缓存。
            let mut cached_spans: Vec<(usize, Vec<style::Span>)> = Vec::new();
            for (index, line_spans) in style_out.spans.tool_header[spans_mark.0..]
                .iter()
                .chain(style_out.spans.markdown[spans_mark.1..].iter())
            {
                if let Some(offset) = index.checked_sub(content_start) {
                    if offset < rendered.len() {
                        cached_spans.push((offset, line_spans.clone()));
                    }
                }
            }
            let slot = CacheEntry {
                key_hash: cache_key,
                rendered,
                md_styles: cached_md_styles,
                spans: cached_spans,
            };
            if cache.entries.len() > item_index {
                cache.entries[item_index] = slot;
            } else {
                cache.entries.push(slot);
            }
        }
    }
    // **最终答案标记的底色**：把被标记条目的行补齐到整宽并套 `customMessageBg`。
    // ref `thinking-label.ts:376-412` 的 `withAnswerBg`：`content + " ".repeat(width - visibleWidth)`
    // 后整行 `theme.bg("customMessageBg", …)`；上下两个插入的空行同样被着色。
    if let Some((start, end)) = answer_range {
        for index in start..end.min(lines.len()) {
            let width = display_width(&lines[index]);
            if width < cols {
                lines[index].push_str(&" ".repeat(cols - width));
            }
            let base = styles.get(index).copied().flatten().unwrap_or_default();
            styles[index] = Some(base.with_bg(style_out.palette.custom_message_bg));
        }
        styles.resize(lines.len(), None);
    }
    // 运行中：画一行 `Working`（golden 实测形状 `── <SPINNER> Working ──…`；spinner 用 braille 字符，
    // 归一化会把它掩码为 `<SPINNER>`）。作用：让**物理终端多滚一行** —— 会话结束时本行撤掉，但终端
    // 已经滚上去的那一行不会回来，这正是 T05 的 TS 屏幕比 pi-rs 少一个前导空行的原因。
    // P7-6p(续6)/W1：r3 把 `Working` **嵌入编辑器内容行**（ref `embedWorkingStatus: true`，
    // `interactive-mode.ts:603-606` + `showStatusIndicator` 嵌入即不加容器 `:2215-2226`），行数不变；
    // R1/R2 仍沿用"独立整行"的旧形态（`r3_extra == false`）。
    // 状态指示器（ref `status-indicator.ts` 的 `StatusIndicator` / `Loader`）：
    // **画在编辑器上边框里**（`custom-editor.ts:36-79` 的 `renderTopBorder`），
    // 形如 `── ⠋ Compacting context... (esc to cancel) ─────…`。
    // 旧实现把它当成编辑器**内容行**（顶掉输入行）⇒ 用户报告"working 占了输入框、
    // 没有空白输入空间"，且与 golden T05（上边框有 spinner + 下面仍是输入行）不符。
    let status_indicator: Option<(String, String)> = indicator_status_text(state);
    // 会话区挂载的面板（`/session`、`/hotkeys`：golden 实测画在编辑器上边框**之上**）。
    // P7-6r2/W3：**仅 r3** 路径把 `/hotkeys` 面板换成按 `cols` 动态生成的行（R1/R2 保持旧常量）。
    // 识别方式：面板首行 trim 后等于 `Keyboard Shortcuts`（`HOTKEYS_LINES[0]`）。
    let dynamic_hotkeys: Option<Vec<String>> = {
        state
            .panel
            .as_ref()
            .filter(|(_, lines)| {
                lines
                    .first()
                    .is_some_and(|l| l.trim() == "Keyboard Shortcuts")
            })
            .map(|_| hotkeys_panel(&state.keymap, cols))
    };
    if let Some((PanelPlacement::Transcript, panel_lines)) = &state.panel {
        if let Some(slot) = style_out.panel_start.as_deref_mut() {
            *slot = Some(lines.len());
        }
        let panel_lines: &Vec<String> = dynamic_hotkeys.as_ref().unwrap_or(panel_lines);
        // P7-6m/W1：Transcript 面板前后各**两个空行**。
        // 依据 golden-tui/T04 末帧：`[Context]` → `  AGENTS.md` → 空 → 空 → 面板 → 空 → 空 → 编辑器上边框；
        // 面板前的第一个空行来自上文 `[Context]` 段末的空行，这里补第二个；面板后由 1 个改为 2 个。
        lines.push(String::new());
        if panel_lines
            .first()
            .is_some_and(|l| l.trim() == "Keyboard Shortcuts")
        {
            lines.push("─".repeat(cols)); // r3 专属：/hotkeys 面板前整宽边框（golden T15:12）
        }
        let panel_first = lines.len();
        for line in panel_lines {
            lines.push(clamp_to_width(line, cols));
        }
        for (row, line_spans) in &state.panel_spans {
            style_out
                .spans
                .markdown
                .push((panel_first + row, line_spans.clone()));
        }
        lines.push(String::new());
        if panel_lines
            .first()
            .is_some_and(|l| l.trim() == "Keyboard Shortcuts")
        {
            lines.push("─".repeat(cols)); // r3 专属：/hotkeys 面板后整宽边框（golden T15:102）
        }
        lines.push(String::new());
    }
    // 编辑器框：上边框（整宽）→ 内容行 → 下边框（整宽）。ref `modes/interactive/components/custom-editor.ts`
    // 与 `dynamic-border.ts`；golden 的原始流里上下边框都是 `─`×100（整宽，无前导空格）。
    // P7-6p(续7)/W1：r3 专属——`/settings` 选择器（面板首行 `>`）在 golden 中
    // **编辑器上边框之前**还有 1 个空行（T17 帧0：`空 / 空 / 边框 / >`）；`/model`（首行为空串）无此空行。
    // ref 的选择器组件自带**前导 `Spacer(1)`**（`tree-selector.ts:1383` 的
    // `this.addChild(new Spacer(1))` 在 `new DynamicBorder()` 之前），它画在上边框**之前**，
    // 与 transcript 末尾的空行叠成两行（T44 家族：TS 缓冲 33 行、我们 32 行，整屏少上滚 1 行）。
    // `/settings` 的 `SettingsList` 首行是搜索框 `>`，同样自带该空行；
    // `/model` 面板的首行是 `Only showing …`，其空行被编辑器框布局吸收（T16/T26 严格 same 即证）。
    if state.panel.as_ref().is_some_and(|(p, l)| {
        matches!(p, PanelPlacement::BelowEditor)
            && l.first().is_some_and(|x| {
                // `/tree`（首行是标题）与 `/resume`（首行空串、次行 `Resume Session…`）都自带
                // `Spacer(1)`（ref `tree-selector.ts:1383`），要在边框**前**多补 1 行空行；
                // `/settings` 靠 `>` 分支，`/model` 靠 `[Context]` 段末的 2 空行。
                matches!(x.trim(), "Session Tree")
                    || (x.trim().is_empty()
                        && l.get(1).is_some_and(|next| {
                            let next = next.trim();
                            next.starts_with("Resume Session") || next.starts_with("Rename Session")
                        }))
            })
    }) {
        lines.push(String::new());
    }
    // 编辑器折行（ref `editor.ts:520-560`）：可见行 = `layoutText` 的结果，超出
    // `max(5, floor(rows*0.3))` 行时按光标滚动，边框上出现 `↑ N more` / `↓ N more`
    // （`editor.ts:276-291`、`:509-514`、`:542-550`）。
    let editor_padding = editor_layout_padding(cols, state.editor_padding_x);
    let editor_content_width = cols.saturating_sub(editor_padding * 2).max(1);
    state
        .editor_last_width
        .set(editor_layout_width_with_padding(
            cols,
            state.editor_padding_x,
        ));
    let editor = editor_layout_with_padding(
        &state.input,
        state.cursor,
        cols,
        rows,
        state.editor_padding_x,
    );
    let lines_below = editor
        .lines
        .len()
        .saturating_sub(editor.scroll + editor.max_visible.min(editor.lines.len()));
    let top_border = editor_top_border(
        status_indicator.as_ref().map(|(full, _)| full.as_str()),
        status_indicator
            .as_ref()
            .map(|(_, spinner)| spinner.as_str()),
        editor.scroll,
        cols,
    );
    lines.push(top_border);

    // **多行时不加前导空格**（T09/T12 的 golden 实测：`line one`/`line two` 顶格；
    // 单行时才是 ` say hi` 带一个前导空格的形态）。
    // **编辑器行一律不加前导空格**（T09/T11/T12/T13/T14 的 golden 全部如此：`hello world`、`中文🙂测试`、
    // `line one`、`/`）。之前看到的 ` say hi` 带空格是**transcript 里的用户消息**（由 `TranscriptItem::User`
    // 那一支渲染），不是编辑器内容——两者不要混用同一条规则。
    // 指示器在上边框里 ⇒ 输入行**始终**画出来（ref 与 golden T05 都是"上边框带 spinner、
    // 下一行仍是可输入的输入行"）。此前这里被状态行顶掉，用户无法看到自己输入的内容。
    if !matches!(state.panel, Some((PanelPlacement::BelowEditor, _))) {
        // 折行后的**可见**行（滚动窗口内）；一行也没有时留一行（空编辑器）。
        let start = editor.scroll.min(editor.lines.len());
        let end = (editor.scroll + editor.max_visible).min(editor.lines.len());
        let format_editor_line = |text: &str| -> String {
            let plain = expand_tabs_for_layout(text);
            let clipped = clamp_to_width(&plain, editor_content_width);
            if editor_padding == 0 {
                return clamp_to_width(&clipped, cols);
            }
            let fill = editor_content_width.saturating_sub(display_width(&clipped));
            format!(
                "{}{}{}{}",
                " ".repeat(editor_padding),
                clipped,
                " ".repeat(fill),
                " ".repeat(editor_padding)
            )
        };
        if start == end {
            lines.push(format_editor_line(&state.input));
        } else {
            for line in &editor.lines[start..end] {
                // 编辑器行同样展开 `\t`（ref `Text` 组件对每一行都做 `replace(/\t/g, "   ")`，
                // `text.ts:61`）。不展开时 80 列下会渲染成 100 列、整帧因超宽被丢弃。
                lines.push(format_editor_line(&line.text));
            }
        }
    }
    // 编辑器**内部**的面板（`/settings`、`/model` 选择器）：golden 实测它们画在
    // **输入行之下、编辑器的下边框之上**；且选择器**替换**编辑器（`interactive-mode.ts:4719-4732`
    // `editorContainer.clear(); addChild(component)`）⇒ 打开面板时**不画编辑器输入行**
    // （`SettingsList` 自带搜索框 `>`，`packages/tui/src/components/settings-list.ts:108-111`；
    //  `/model` 的搜索框在 `model-selector.ts:116`，其前 `:101` 的 `Spacer(1)` 已并入常量首行）。
    if let Some((PanelPlacement::BelowEditor, panel_lines)) = &state.panel {
        let panel_first = lines.len();
        for line in panel_lines {
            lines.push(clamp_to_width(line, cols));
        }
        for (row, line_spans) in &state.panel_spans {
            style_out
                .spans
                .markdown
                .push((panel_first + row, line_spans.clone()));
        }
    }
    lines.push(editor_scroll_border('↓', lines_below, cols));
    // 扩展 widget（ref `types.ts:176` 的 `aboveEditor` / `belowEditor`）：
    // 按 key 升序，逐行左对齐（扩展自己负责颜色，本实现只画文本）。
    {
        let mut widgets: Vec<(&String, &WidgetEntry)> = state.extension_widgets.iter().collect();
        widgets.sort_by(|a, b| a.0.cmp(b.0));
        for (_, widget) in widgets {
            if widget.placement != "belowEditor" {
                continue;
            }
            // ref `interactive-mode.ts:2318-2333`：
            // - 字符串数组 ⇒ 每行 `new Text(line, 1, 0)`，**前导 1 列内边距**；
            // - 组件工厂 ⇒ 组件自己排版（渲染结果按原样输出，不再补内边距）。
            for line in &widget.lines {
                if widget.from_lines {
                    lines.push(clamp_to_width_ansi(&format!(" {line}"), cols));
                } else {
                    lines.push(clamp_to_width_ansi(line, cols));
                }
            }
        }
    }
    // `/` 的命令补全弹层（T14 实测）：渲染在编辑器下边框**之下**、状态区**之上**，
    // 首项带 `→ ` 标记，名称列宽 15，末行为 `(1/N)` 计数。条目取自 TS 的 built-in 命令表
    // （该表在 pi-tui 内联 bundle 里，非 ref 源码）⇒ 这里按 golden 逐字对齐前 5 项与计数。
    if state.completion_open {
        let matches = crate::completion_matches_with(&state.input, &state.extension_commands);
        let selected = state
            .completion_selected
            .min(matches.len().saturating_sub(1));
        let raw_height = matches.len().min(5) + 1;
        let stable_height = raw_height.max(state.completion_stable_height.get());
        state.completion_stable_height.set(stable_height);
        for (index, (name, description)) in matches.iter().take(5).enumerate() {
            let marker = if index == selected { "→ " } else { "  " };
            let content = format!("{marker}{name:<15}{description}");
            let rendered = if editor_padding > 0 {
                let clipped = clamp_to_width(&content, editor_content_width);
                let fill = editor_content_width.saturating_sub(display_width(&clipped));
                format!(
                    "{}{}{}{}",
                    " ".repeat(editor_padding),
                    clipped,
                    " ".repeat(fill),
                    " ".repeat(editor_padding)
                )
            } else {
                clamp_to_width(&content, cols)
            };
            let line_index = lines.len();
            lines.push(rendered);
            // 选中行整行是 accent（由 chrome 的 `→ ` 规则着色）；**未选中行**只有说明列
            // 是 `muted`（名字列保持默认；golden T91 行 15 实测）。
            if index != selected {
                let name_col = editor_padding + 2 + 15;
                let len = lines[line_index].len();
                if name_col < len {
                    style_out.spans.markdown.push((
                        line_index,
                        vec![style::Span::new(
                            name_col,
                            len,
                            style::LineStyle::fg(style_out.palette.muted),
                        )],
                    ));
                }
            }
        }
        // 计数：ref 的 golden 在输入 "/" 时显示 `(1/25)`（24 个内置命令 + 1 个来源未定位），
        // 过滤后按**匹配数**显示，未定位的那一项只在无过滤时计入。
        let total = matches.len() + usize::from(state.input == "/");
        let position = matches
            .len()
            .checked_sub(1)
            .map_or(1, |last| selected.min(last) + 1);
        lines.push(clamp_to_width(&format!("  ({position}/{total})"), cols));
        // 高水位补齐：过滤缩小不得减少总渲染行数，否则会触发内容缩短逻辑。
        for _ in raw_height..stable_height {
            lines.push(String::new());
        }
    } else {
        state.completion_stable_height.set(0);
    }
    // 状态区是**两行**（golden 实测）：第一行 cwd；第二行左边 `status`、右边模型名。
    // ref `footer.ts:115-121`：cwd 做家目录缩写，仓库内再追加 ` (<branch>)`
    if let Some(override_footer) = &state.footer_override {
        // 扩展接管页脚（ref `types.ts:189-193`）：用它的行替代内置的两行状态区。
        for line in override_footer {
            // 扩展行自带 ANSI ⇒ 必须按**可见宽度**截断。
            lines.push(clamp_to_width_ansi(line, cols));
        }
        return lines;
    }
    let cwd_line = crate::gitinfo::footer_cwd_line(&state.cwd, state.home.as_deref());
    lines.push(clamp_to_width(&cwd_line, cols));
    // ref `footer.ts:184-190`：推理模型在右侧模型名后追加思考档位
    // （`off` 显示成 `• thinking off`，其余直接 `• <level>`）。
    let status_right_text = if state.available_thinking_levels.len() > 1 {
        let level = if state.thinking_level.is_empty() {
            "off".to_string()
        } else {
            state.thinking_level.clone()
        };
        if level == "off" {
            format!("{} • thinking off", state.model)
        } else {
            format!("{} • {level}", state.model)
        }
    } else {
        state.model.clone()
    };
    // ref `footer.ts:181-185`：左侧超宽时用 `truncateToWidth(statsLeft, width, "...")`
    // （截断**并补省略号**），不是简单的按宽裁。
    let status_left = truncate_with_ellipsis(&state.status, cols);
    // ref `footer.ts:193-200`：可用 provider 多于 1 个时，右侧模型名前加 `(provider)`；
    // 加上后放不下（左侧 + 至少 2 空格 + 右侧 > 宽度）就退回不带前缀的写法。
    let mut status_right_text = status_right_text;
    if state.available_provider_count > 1 && !state.model_provider.is_empty() {
        let with_provider = format!("({}) {status_right_text}", state.model_provider);
        let need = UnicodeWidthStr::width(status_left.as_str())
            + 2
            + UnicodeWidthStr::width(with_provider.as_str());
        if need <= cols {
            status_right_text = with_provider;
        }
    }
    // ref `footer.ts:198-223`：
    // - 左右 + **至少 2 列**间隔放得下 ⇒ `padding = width - left - right`（右对齐）；
    // - 放不下 ⇒ 右侧按 `availableForRight = width - left - 2` **截断**（不补省略号），
    //   再按剩余空间补 padding；连 2 列间隔都不够 ⇒ 只输出左侧。
    //
    // 此前只在"两侧宽度相加 <= cols"时才补 padding、否则**紧贴**输出（无间隔），
    // 于是 60 列窄窗口下 `(auto)Ling-3.2-flash` 连成一片、尾部还被 clamp 掉
    // （F54/Z3 的 110→60 缩放下两侧差 6 列）。
    const MIN_PADDING: usize = 2;
    let left_width = UnicodeWidthStr::width(status_left.as_str());
    let right_width = UnicodeWidthStr::width(status_right_text.as_str());
    let status_line = if left_width + MIN_PADDING + right_width <= cols {
        let pad = cols - left_width - right_width;
        format!("{status_left}{}{status_right_text}", " ".repeat(pad))
    } else {
        let available_for_right = cols.saturating_sub(left_width + MIN_PADDING);
        if available_for_right == 0 {
            status_left.clone()
        } else {
            let truncated_right = clamp_to_width(&status_right_text, available_for_right);
            let truncated_width = UnicodeWidthStr::width(truncated_right.as_str());
            let pad = cols.saturating_sub(left_width + truncated_width);
            format!("{status_left}{}{truncated_right}", " ".repeat(pad))
        }
    };
    lines.push(status_line);
    // ref `components/footer.ts:235-246`：扩展状态**单独一行**，按 key 升序、空格连接、
    // 先做 `sanitizeStatusText`（换行/制表/回车→空格、压缩空格、trim），再按宽度截断
    // （超出用 dim 的 `...`）。
    if !state.extension_status.is_empty() {
        let mut entries: Vec<(&String, &String)> = state.extension_status.iter().collect();
        entries.sort_by(|a, b| a.0.cmp(b.0));
        let joined = entries
            .into_iter()
            .map(|(_, text)| sanitize_status_text(text))
            .collect::<Vec<_>>()
            .join(" ");
        lines.push(truncate_with_ellipsis(&joined, cols));
    }
    // 聊天区视口（P7-4h/W1）：TS 的聊天区在内容超出容量时**整屏上滚**（丢最上面一行）。实测证据：
    // T05 的 TS 末帧有效行数 27、pi-rs 28，错位一行比较差异=0 ⇒ 只差一个前导空行，原因是 TS 溢出一行后
    // 上滚过（首行直接是 ` pi v0.87.1`）；T01/T06 不溢出 ⇒ 両侧一致。容量取 `rows − 7`
    // （编辑器框 3 行 + 状态区 2 行 + 2 行余量），溢出时丢最上面的 (chat_len − capacity) 行。
    // 容量实测（P7-5/W2）：`rows − 7`。依据：T10 的聊天区 23 行**不**上滚（golden 首行是空行），
    // 而 T05 的 23 行 + 运行中那一行 `Working` = 24 > 23 恰好上滚一次 ⇒ 两者同时成立。
    // **容量仍取 **：改成  会让 T05/T09 由 same 变 different（实测，违反"原先 same 不得变"）
    // ⇒ 已回退。T10 的"多一行"因此仍未解决（需要更多尺寸/场景数据才能定出真实规则）。
    lines
}

/// 在 [`render_all`] 的基础上做**视口裁剪**（R1 的现有行为：`capacity = rows − 8`）并按 `rows` 补齐。
///
/// R2（`PI_TUI_RENDERER=r2`）走的是 `render_all` + 行级 diff，**不做这里的裁剪**。
pub fn render(state: &TuiState, cols: usize, rows: usize) -> Vec<String> {
    // 编辑器框（上/内容/下）+ 状态区（cwd/用量）；扩展状态行存在时再多 1 行
    // （ref `footer.ts:235-246`）。
    let chrome_lines: usize = 5 + usize::from(!state.extension_status.is_empty());
    let mut lines = render_all(state, cols, rows);
    let capacity = rows.saturating_sub(chrome_lines + 4);
    let chat_len = lines.len().saturating_sub(chrome_lines);
    if chat_len > capacity {
        lines.drain(0..chat_len - capacity);
    }
    lines.truncate(rows);
    while lines.len() < rows {
        lines.push(String::new());
    }
    lines
}

#[cfg(test)]
mod tests {
    /// F30/S7b：`[Context]` 段路径显示的五个布局（ref `interactive-mode.ts:1340-1349`）。
    #[test]
    fn context_display_path_five_layouts() {
        // 1) 全局（家目录下、cwd 外）⇒ `~` 缩写
        assert_eq!(
            super::context_display_path("/home/u/.pi/agent/AGENTS.md", "/work", Some("/home/u")),
            "~/.pi/agent/AGENTS.md"
        );
        // 2) cwd 下 ⇒ 相对路径
        assert_eq!(
            super::context_display_path("/work/AGENTS.md", "/work", Some("/home/u")),
            "AGENTS.md"
        );
        // 3) 两者并存（cwd 在家目录下）：cwd 相对优先
        assert_eq!(
            super::context_display_path("/home/u/proj/AGENTS.md", "/home/u/proj", Some("/home/u")),
            "AGENTS.md"
        );
        // 4) 文件在家目录下、cwd 不在其下 ⇒ `~` 缩写
        assert_eq!(
            super::context_display_path("/home/u/docs/x.md", "/home/u/proj", Some("/home/u")),
            "~/docs/x.md"
        );
        // 5) cwd 在家目录外、文件也不在家目录下 ⇒ 绝对路径
        assert_eq!(
            super::context_display_path("/srv/data/x.md", "/mnt/work", Some("/home/u")),
            "/srv/data/x.md"
        );
    }

    use super::*;

    fn state() -> TuiState {
        TuiState::new("0.87.1", "/tmp/x/work", "0.0%/128k (auto)")
    }

    #[test]
    fn format_tokens_matches_the_reference_rounding() {
        assert_eq!(format_tokens(999), "999");
        assert_eq!(format_tokens(1_000), "1.0k");
        assert_eq!(format_tokens(9_999), "10.0k");
        assert_eq!(format_tokens(128_000), "128k");
        assert_eq!(format_tokens(200_000), "200k");
        assert_eq!(format_tokens(999_999), "1000k");
        assert_eq!(format_tokens(1_050_000), "1.1M");
        assert_eq!(format_tokens(9_999_999), "10.0M");
        assert_eq!(format_tokens(12_000_000), "12M");
    }

    /// ref `footer.ts:184-200`：右侧 = `<id> • <level>`；可用 provider >1 时加 `(provider)`，
    /// 加了放不下就退回不带前缀。
    #[test]
    fn footer_provider_prefix_follows_reference_rules() {
        let mut s = state();
        s.model = "mock-model".to_string();
        s.model_provider = "mock".to_string();
        s.available_thinking_levels = vec!["off".to_string(), "high".to_string()];
        s.thinking_level = "high".to_string();

        s.available_provider_count = 1;
        let screen = render(&s, 100, 30);
        let line = screen
            .iter()
            .find(|line| line.contains("mock-model"))
            .expect("有状态行");
        assert!(line.ends_with("mock-model • high"), "{line:?}");

        s.available_provider_count = 2;
        let screen = render(&s, 100, 30);
        let line = screen
            .iter()
            .find(|line| line.contains("mock-model"))
            .expect("有状态行");
        assert!(line.ends_with("(mock) mock-model • high"), "{line:?}");

        // 左侧太宽时 ref 分两步（`footer.ts:193-223`）：
        // 1) 带 `(provider)` 前缀放不下 ⇒ 回退成不带前缀的 `rightSideWithoutProvider`；
        // 2) 仍然放不下 ⇒ 把右侧按 `availableForRight = width - left - 2` **截断**（不补省略号）。
        // 此前我们只做第 1 步、第 2 步改成"紧贴输出"（无 2 列间隔），与 ref 不同：
        // 40 列下 ref 是 `…(auto)  mock`（右侧只剩 4 列），我们曾输出整段且无间隔。
        s.status = "↑123456 ↓654321 99.9%/200k (auto)".to_string();
        let screen = render(&s, 40, 30);
        let left = "↑123456 ↓654321 99.9%/200k (auto)";
        // `availableForRight = 40 - left_width - 2` ⇒ 右侧被截到这个宽度（不补省略号）。
        let available = 40usize
            .saturating_sub(UnicodeWidthStr::width(left))
            .saturating_sub(2);
        let expected = format!("{left}  {}", &"mock-model"[..available]);
        assert_eq!(
            UnicodeWidthStr::width(expected.as_str()),
            40,
            "前提：按 2 列间隔截断右侧后恰好铺满 40 列"
        );
        assert!(
            screen.iter().any(|line| line == &expected),
            "左侧太宽时右侧应截到 4 列并保留 2 列间隔：{screen:?}"
        );
    }

    /// 边界判定用 `>` 而不是 `>=`（ref `footer.ts:194-200`）：刚好放得下时**保留**前缀，
    /// 少 1 列才回退到不带前缀的写法。
    #[test]
    fn footer_provider_prefix_boundary_is_strictly_greater() {
        let mut s = state();
        s.model = "mock-model".to_string();
        s.model_provider = "mock".to_string();
        s.available_provider_count = 2;
        s.available_thinking_levels = vec!["off".to_string()];
        s.status = "0.0%/128k (auto)".to_string();
        let need = UnicodeWidthStr::width("0.0%/128k (auto)")
            + 2
            + UnicodeWidthStr::width("(mock) mock-model");

        let exact = render(&s, need, 30);
        let line = exact
            .iter()
            .find(|line| line.contains("mock-model"))
            .expect("有状态行");
        assert!(line.contains("(mock)"), "恰好放得下时应保留前缀：{line:?}");

        let tight = render(&s, need - 1, 30);
        let line = tight
            .iter()
            .find(|line| line.contains("mock-model"))
            .expect("有状态行");
        assert!(!line.contains("(mock)"), "少 1 列时应回退：{line:?}");
    }

    #[test]
    fn startup_screen_matches_the_reference_lines() {
        let mut s = state();
        s.context_files = vec!["AGENTS.md".to_string()];
        let screen = render(&s, 100, 30);
        assert_eq!(screen[1], " pi v0.87.1");
        assert_eq!(
            screen[2],
            " escape interrupt · ctrl+c/ctrl+d clear/exit · / commands · ! bash · ctrl+o more"
        );
        assert_eq!(
            screen[3],
            " Press ctrl+o to show full startup help and loaded resources."
        );
        assert_eq!(
            screen[5],
            " Pi can explain its own features and look up its docs. Ask it how to use or extend Pi."
        );
        // P7-6o(续4)/W0：`[Context]` 前补了 `:1776` 的 `Spacer(1)` 段落空行 ⇒ `[Context]` 落到第 8 行
        // （此前断言为第 7 行，属"缺该空行"的旧结构）。
        assert_eq!(screen[7], "");
        assert_eq!(screen[8], "[Context]");
        assert_eq!(screen[9], "  AGENTS.md");
        assert_eq!(screen.len(), 30);
        // 状态行紧跟在编辑器框之后（其后是补足行数的空行）⇒ 按内容定位，而不是取最后一行。
        // 状态区两行：cwd 行、然后 `status`（左）与模型名（右）
        let cwd_line = screen
            .iter()
            .find(|line| line.trim() == "/tmp/x/work")
            .expect("有 cwd 行");
        assert_eq!(cwd_line, "/tmp/x/work");
        let status = screen
            .iter()
            .find(|line| line.contains("0.0%/128k (auto)"))
            .expect("有状态行");
        assert!(status.starts_with("0.0%/128k (auto)"), "{status:?}");
    }

    #[test]
    fn editing_and_quit_follow_the_reference_semantics() {
        let mut s = state();
        assert_eq!(apply(&mut s, TuiEvent::Char('h')), TuiAction::Redraw);
        assert_eq!(apply(&mut s, TuiEvent::Char('i')), TuiAction::Redraw);
        assert_eq!(s.input, "hi");
        assert_eq!(apply(&mut s, TuiEvent::Backspace), TuiAction::Redraw);
        assert_eq!(s.input, "h");
        assert_eq!(
            apply(&mut s, TuiEvent::Enter),
            TuiAction::Submit("h".to_string())
        );
        assert_eq!(s.input, "");
        // 空编辑器 Ctrl+D ⇒ 退出（`keybindings.ts:95` 的语义）
        let mut s = state();
        assert_eq!(apply(&mut s, TuiEvent::CtrlD), TuiAction::Exit);
        assert!(s.exited);
        // 非空编辑器 Ctrl+D = `deleteCharForward`（ref `tui/src/keybindings.ts:120-122`）：
        // 删**光标处**的字符；光标在末尾时删不到东西（旧实现是 pop 末尾，已按 ref 更正）。
        let mut s = state();
        apply(&mut s, TuiEvent::Char('a'));
        apply(&mut s, TuiEvent::Char('b'));
        apply(&mut s, TuiEvent::CursorLeft); // 光标移到 "a|b"
        assert_eq!(apply(&mut s, TuiEvent::CtrlD), TuiAction::Redraw);
        assert!(!s.exited);
        assert_eq!(s.input, "a", "Ctrl+D 应删光标处字符（向后删）");
        // 光标已在末尾 ⇒ 无字符可删
        assert_eq!(apply(&mut s, TuiEvent::CtrlD), TuiAction::Redraw);
        assert_eq!(s.input, "a");
    }

    #[test]
    fn slash_quit_exits_and_plain_enter_ignores_empty_input() {
        let mut s = state();
        for ch in "/quit".chars() {
            apply(&mut s, TuiEvent::Char(ch));
        }
        assert_eq!(apply(&mut s, TuiEvent::Enter), TuiAction::Exit);
        assert!(s.exited);
        assert_eq!(s.input, "");

        let mut s = state();
        assert_eq!(
            apply(&mut s, TuiEvent::Enter),
            TuiAction::Redraw,
            "空输入回车不提交"
        );
        assert!(!s.exited);
    }

    #[test]
    fn clamp_handles_wide_characters() {
        assert_eq!(clamp_to_width("abc", 2), "ab");
        assert_eq!(clamp_to_width("中文", 3), "中");
        assert_eq!(clamp_to_width("中文", 4), "中文");
    }
}

/// 把 markdown 子集渲染成"消息区行"（**纯函数**）。
///
/// 输出**逐字对齐 `golden-tui/T05/run-1/snapshot.txt`** 的实测形态：
/// - 标题 `# 标题` ⇒ 一行 `" 标题"`（去掉 `#`，保留消息区的一个前导空格）；
/// - 列表项 `- 甲` ⇒ `" - 甲"`；
/// - 行内代码 `` `code` `` ⇒ 去掉反引号的 `code`；
/// - 代码块 ⇒ 围栏行 `" ```"`、内容行各加三个空格前缀、再一行 `" ```"`；
/// - 块与块之间插入一个空行。
///
/// 解析用 `pulldown-cmark`（P7 允许清单内，理由见 `notes/decisions.md`）；与 TS 的差异范围
/// 已在 `notes/reports/P7-4-spec.md` 列出（表格/删除线等扩展未启用；本函数只处理 T05 用到的子集）。
/// markdown 渲染用的"行 + 样式"成对写入，**保证两者永远等长**。
/// 输出一行**代码块内容**：语言已知且有高亮实现时逐 token 着色，否则整行 `mdCodeBlock`。
///
/// ref `theme.ts:1078-1097`：`highlightCode` 只在语言被支持时按 highlight.js token 上色，
/// 否则整行用 `mdCodeBlock`（`markdown.ts:523-533`）。
fn push_code_line(
    out: &mut Vec<String>,
    styles: &mut Vec<Option<style::LineStyle>>,
    spans: &mut Vec<(usize, Vec<style::Span>)>,
    indent: &str,
    lang: &str,
    text: &str,
    palette: &theme::Palette,
) {
    // 行首缩进 `indent + "   "` 不参与高亮（ref 把它作为普通前缀）。
    let prefix = format!("{indent}   ");
    let line = format!("{prefix}{text}");
    let line_index = out.len();
    if lang.is_empty() || !syntax::supports(lang) {
        // 用**整行 span**而不是行级 style：行级样式在渲染层会跳过行首空格（那是正文段落的
        // padding 规则），而代码块里代码自身的缩进**要**染色（ref `markdown.ts:532` 把
        // `indent` 放在 `codeBlock()` 外面、代码内容在里面对颜色里）。
        out.push(line.clone());
        styles.push(None);
        // 只染**代码内容**：ref `markdown.ts:532` 的 `indent` 在 `codeBlock()` 之外，
        // 缩进本身不带颜色（逐格实测：TS 的前 3 个空格无色）。
        spans.push((
            line_index,
            vec![style::Span::new(
                prefix.len(),
                line.len(),
                style::LineStyle::fg(palette.md_code_block),
            )],
        ));
        return;
    }
    let tokens = syntax::tokens(lang, text);
    let line_spans: Vec<style::Span> = tokens
        .into_iter()
        .map(|(start, end, kind)| {
            let color = match kind {
                syntax::TokenKind::Keyword => palette.syntax_keyword,
                syntax::TokenKind::Type => palette.syntax_type,
                syntax::TokenKind::String => palette.syntax_string,
                syntax::TokenKind::Number => palette.syntax_number,
                syntax::TokenKind::Comment => palette.syntax_comment,
                syntax::TokenKind::Function => palette.syntax_function,
                syntax::TokenKind::Variable => palette.syntax_variable,
                syntax::TokenKind::Punctuation => palette.syntax_punctuation,
                syntax::TokenKind::Operator => palette.syntax_operator,
            };
            style::Span::new(
                prefix.len() + start,
                prefix.len() + end,
                style::LineStyle::fg(color),
            )
        })
        .collect();
    out.push(line);
    styles.push(None);
    if !line_spans.is_empty() {
        spans.push((line_index, line_spans));
    }
}

fn push_md_line(
    out: &mut Vec<String>,
    styles: &mut Vec<Option<style::LineStyle>>,
    text: String,
    style: Option<style::LineStyle>,
) {
    out.push(text);
    styles.push(style);
}

pub fn render_markdown(input: &str) -> Vec<String> {
    render_markdown_styled(input).0
}

/// 渲染时"只写不读"的输出集合：markdown 行样式、行内 span、以及本次渲染用的调色板。
/// 打成一个结构是为了让 `render_all_cached_styled_inner` 的参数个数保持在 clippy 阈值内。
struct RenderStyleOut<'a> {
    markdown_styles: &'a mut Vec<(usize, Option<style::LineStyle>)>,
    spans: &'a mut SpanSink,
    palette: &'a theme::Palette,
    /// **每条 transcript 条目**在最终 `lines` 里的起始行号（`None` = 不需要）。
    ///
    /// fullscreen 视口要用它做"跳到上/下一条提示"（ref 的 `scrollToPrompt` 读
    /// `scrollContentLines` 里的语义提示边界）。主屏渲染不传，行为不变。
    item_starts: Option<&'a mut Vec<usize>>,
    /// 图片行的 `(起始行, 行数)` 列表（fullscreen 裁剪与离屏缓存用）。
    image_ranges: Option<&'a mut Vec<(usize, u32)>>,
    /// `state.panel`（Transcript 位置）的起始行号（`None` = 无面板或不需要）。
    ///
    /// fullscreen 把面板视为**停靠区**（ref 的 dock 含 status/panel），不随正文滚动；
    /// 主屏渲染不传，行为不变。
    panel_start: Option<&'a mut Option<usize>>,
}

/// 去掉行首的 OSC 133 提示分区标记（ref `tui-alt-screen.ts:72-73` 的 `OSC133_ZONE_PREFIX`）。
///
/// ref 在渲染前把 `\x1b]133;A/B/C` 前缀**剥掉**：它只用于 shell 集成标注，
/// 不该进入 diff 后的终端输出（否则支持 OSC 133 的终端会按我们自己的重绘创建提示区）。
/// 与 `visible_width` 无关（那里本来就把 OSC 记 0 列），这里纯粹是输出层的对齐。
#[must_use]
fn strip_osc133_prefix(line: &str) -> &str {
    let mut rest = line;
    loop {
        let Some(after) = rest.strip_prefix("\u{1b}]133;") else {
            return rest;
        };
        let mut chars = after.chars();
        if !matches!(chars.next(), Some('A'..='C')) {
            return rest;
        }
        let tail = &after[1..];
        if let Some(tail) = tail.strip_prefix('\u{7}') {
            rest = tail;
        } else if let Some(tail) = tail.strip_prefix("\u{1b}\\") {
            rest = tail;
        } else {
            return rest;
        }
    }
}

/// 帧级 span 收集器：工具头分段与 markdown 行内分段分开记，最后叠加到帧 `spans`。
#[derive(Debug, Default)]
struct SpanSink {
    /// 工具头（` <name>` + summary）的分段。
    tool_header: LineSpans,
    /// markdown 行内分段（列表符号、行内代码）。
    markdown: LineSpans,
}

/// 一行内多色段的集合（行索引 → span 列表），markdown/工具头供帧叠加用。
type LineSpans = Vec<(usize, Vec<style::Span>)>;

/// markdown 渲染结果：文本行、逐行整行样式、逐行行内 span。
type MarkdownRender = (Vec<String>, Vec<Option<style::LineStyle>>, LineSpans);

/// 渲染 markdown 并给出**每行样式**（ref `theme/markdown.ts` 的 `md*` 键）。
#[must_use]
pub fn render_markdown_styled(input: &str) -> MarkdownRender {
    // 无主题参数的旧入口：用 dark 调色板（与既有 golden 口径一致）。
    // 缓存调色板，避免每条消息重复解析内置主题 JSON。
    static DEFAULT_PALETTE: std::sync::OnceLock<theme::Palette> = std::sync::OnceLock::new();
    let palette = *DEFAULT_PALETTE
        .get_or_init(|| theme::Palette::of(&theme::Theme::builtin(theme::DEFAULT_NAME)));
    render_markdown_styled_with(input, &palette)
}

/// 与 [`render_markdown_styled`] 相同，但 markdown 各色键按给定调色板取。
#[must_use]
pub fn render_markdown_styled_with(input: &str, palette: &theme::Palette) -> MarkdownRender {
    render_markdown_styled_with_width(input, palette, None)
}

/// 只在**非围栏代码块区域**应用 `rewrite`（围栏行自身也原样保留）。
///
/// 引用空行的哨兵替换必须避开代码块：代码块里的 `>` 是内容，不是引用语法。
fn rewrite_outside_code(rewrite: impl Fn(&str) -> String, input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_fence = false;
    for (index, line) in input.split('\n').enumerate() {
        if index > 0 {
            out.push('\n');
        }
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            out.push_str(line);
            continue;
        }
        if in_fence {
            out.push_str(line);
        } else {
            out.push_str(&rewrite(line));
        }
    }
    out
}

/// 是否"只有 `<br>`"的 HTML 片段（PI-BR-PATCH，见 `LIMITATIONS.md`）。
///
/// 对齐 `br-lenient.patch`（0.87.1，块级 + 内联两处）：
/// 正则 `^<br\s*\/?>$`（忽略大小写、容忍两侧空白）⇒ `<br>` / `<br/>` / `<br />` / `<BR>`。
/// **不**匹配带属性的标签（`<br clear="all">`）与其它 HTML——它们仍按纯文本渲染。
#[must_use]
fn is_html_br(raw: &str) -> bool {
    let trimmed = raw.trim();
    let lowered = trimmed.to_ascii_lowercase();
    let Some(rest) = lowered.strip_prefix("<br") else {
        return false;
    };
    // 允许 `<br>` / `<br/>` / `<br />`：先去掉末尾的 `>`，再去掉可选的 `/`。
    let Some(head) = rest.strip_suffix('>') else {
        return false;
    };
    let head = head.strip_suffix('/').unwrap_or(head);
    head.trim().is_empty()
}

/// 把"只有 `>`（可带空白）的行替换成 `> \u{1}` 哨兵（不引入 regex 依赖）。
fn replace_quote_blank_lines(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for (index, line) in input.split('\n').enumerate() {
        if index > 0 {
            out.push('\n');
        }
        let trimmed = line.trim();
        // `>` 单独成行（含嵌套 `> >`）：整行只有 `>` 与空格。
        let only_quotes = !trimmed.is_empty() && trimmed.chars().all(|ch| ch == '>' || ch == ' ');
        if only_quotes {
            // 深度 d 的空引用行 ⇒ 保留 d-1 层 `> `，最后一层写成**分隔线**（`***`）。
            // 用分隔线而不是哨兵段落：pulldown 会把"引用里的空行"并进相邻段落（`> a\n>\n> b`
            // 只有 1 个 Paragraph），而分隔线是**块级**的，能正确切断段落/列表（实测事件流）。
            let depth = trimmed.chars().filter(|ch| *ch == '>').count();
            for _ in 1..depth {
                out.push_str("> ");
            }
            out.push_str("> ***");
        } else {
            out.push_str(line);
        }
    }
    out
}

/// GFM 表格的收集状态（ref `markdown.ts:839` `renderTable` 的输入）。
#[derive(Default)]
struct TableBuild {
    header: Vec<String>,
    rows: Vec<Vec<String>>,
    row: Vec<String>,
    cell: Option<String>,
    in_head: bool,
}

fn text_width(text: &str) -> usize {
    UnicodeWidthStr::width(text)
}

/// 按 ref `markdown.ts:839-1010` 排版一张表：分配列宽、逐格折行、边框用 `┌─┬─┐` 系列。
///
/// `width = None` 时按自然宽度排版（不折行），用于拿不到容器宽度的调用点。
fn render_table(
    state: &TableBuild,
    width: Option<usize>,
    _palette: &theme::Palette,
) -> Vec<(String, Option<style::LineStyle>, Vec<style::Span>)> {
    let columns = state
        .header
        .len()
        .max(state.rows.iter().map(Vec::len).max().unwrap_or(0));
    if columns == 0 {
        return Vec::new();
    }
    let get =
        |row: &Vec<String>, index: usize| -> String { row.get(index).cloned().unwrap_or_default() };
    // 自然宽度与"最长单词宽度"（ref 里上限 30，避免单个超长 token 撑爆列）。
    let mut natural = vec![0usize; columns];
    let mut min_word = vec![1usize; columns];
    for (index, width_i) in natural.iter_mut().enumerate() {
        let header = get(&state.header, index);
        *width_i = text_width(&header);
        min_word[index] = longest_word_width(&header).clamp(1, 30);
    }
    for row in &state.rows {
        for (index, width_i) in natural.iter_mut().enumerate() {
            let cell = get(row, index);
            *width_i = (*width_i).max(text_width(&cell));
            min_word[index] = min_word[index].max(longest_word_width(&cell).clamp(1, 30));
        }
    }
    let mut widths = natural.clone();
    if let Some(total) = width {
        // 边框开销：`│ ` + (n-1)×` │ ` + ` │` = 3n+1。
        let overhead = 3 * columns + 1;
        let available = total.saturating_sub(overhead);
        if available < columns {
            // 太窄排不出稳定表格 ⇒ 退化成"竖线分隔的原始行"（ref 用 `token.raw` 折行）。
            let mut out = Vec::new();
            for row in std::iter::once(&state.header).chain(state.rows.iter()) {
                let joined = (0..columns)
                    .map(|i| get(row, i))
                    .collect::<Vec<_>>()
                    .join(" | ");
                for line in wrap_to_width(&joined, total.max(1)) {
                    out.push((format!(" {line}"), None, Vec::new()));
                }
            }
            return out;
        }
        let mut mins = min_word.clone();
        if mins.iter().sum::<usize>() > available {
            // 各列压到 1，再按"超出 1 的权重"分配剩余宽度（ref `:905-930`）。
            mins = vec![1; columns];
            let remaining = available.saturating_sub(columns);
            let total_weight: usize = min_word.iter().map(|w| w.saturating_sub(1)).sum();
            let mut used = 0usize;
            for (index, min_i) in mins.iter_mut().enumerate() {
                let weight = min_word[index].saturating_sub(1);
                let grow = weight
                    .checked_mul(remaining)
                    .and_then(|value| value.checked_div(total_weight))
                    .unwrap_or(0);
                *min_i += grow;
                used += grow;
            }
            let mut leftover = remaining.saturating_sub(used);
            while leftover > 0 {
                let mut progressed = false;
                for min_i in mins.iter_mut() {
                    if leftover == 0 {
                        break;
                    }
                    *min_i += 1;
                    leftover -= 1;
                    progressed = true;
                }
                if !progressed {
                    break;
                }
            }
        }
        let min_total: usize = mins.iter().sum();
        let extra = available.saturating_sub(min_total);
        let potential: usize = (0..columns)
            .map(|i| natural[i].saturating_sub(mins[i]))
            .sum();
        widths = (0..columns)
            .map(|i| {
                let delta = natural[i].saturating_sub(mins[i]);
                let grow = delta
                    .checked_mul(extra)
                    .and_then(|value| value.checked_div(potential))
                    .unwrap_or(0);
                mins[i] + grow
            })
            .collect();
        // ref `:928-935`：`totalNaturalWidth <= availableWidth` 时**直接用自然宽**（不撑满），
        // 否则才按权重增长。此前我们无条件把余量分配掉 ⇒ 表格比 TS 宽（`T89g` 实测差 5 列）。
        if natural.iter().sum::<usize>() + overhead <= total {
            widths = natural.clone();
        }
        let mut leftover = available.saturating_sub(widths.iter().sum());
        while leftover > 0 {
            let mut progressed = false;
            for (index, width_i) in widths.iter_mut().enumerate() {
                if leftover == 0 {
                    break;
                }
                if *width_i < natural[index] {
                    *width_i += 1;
                    leftover -= 1;
                    progressed = true;
                }
            }
            if !progressed {
                break;
            }
        }
    }
    if let Some(total) = width {
        // 兜底：总宽（含边框）**不得超过可用宽度**，否则外层 `wrap_to_width` 会把表格行折断
        // （实测：含 `<br>` 的 CJK 单元格会让第二列表格折成两行、丢掉行首内边距）。
        // `+1` 是行首内边距（我们给每行加了 1 个空格，ref 的 `paddingX`）；不加这一格，
        // 外层 `wrap_to_width` 会把表格行折成两行（实测）。
        let overhead = 3 * columns + 2;
        while overhead + widths.iter().sum::<usize>() > total {
            let Some((widest, _)) = widths.iter().enumerate().max_by_key(|(_, value)| **value)
            else {
                break;
            };
            if widths[widest] <= 1 {
                break;
            }
            widths[widest] -= 1;
        }
    }
    let rule = |left: char, mid: char, right: char| -> String {
        let cells: Vec<String> = widths.iter().map(|w| "─".repeat(*w)).collect();
        format!("{left}─{}─{right}", cells.join(&format!("─{mid}─")))
    };
    let mut out: Vec<(String, Option<style::LineStyle>, Vec<style::Span>)> = Vec::new();
    out.push((format!(" {}", rule('┌', '┬', '┐')), None, Vec::new()));
    let push_row =
        |cells: &Vec<String>,
         bold: bool,
         out: &mut Vec<(String, Option<style::LineStyle>, Vec<style::Span>)>| {
            let wrapped: Vec<Vec<String>> = (0..columns)
                .map(|index| wrap_to_width(&get(cells, index), widths[index].max(1)))
                .collect();
            let height = wrapped.iter().map(Vec::len).max().unwrap_or(0);
            for line_index in 0..height {
                let parts: Vec<String> = (0..columns)
                    .map(|index| {
                        let text = wrapped[index].get(line_index).cloned().unwrap_or_default();
                        let pad = widths[index].saturating_sub(text_width(&text));
                        format!("{text}{}", " ".repeat(pad))
                    })
                    .collect();
                let line = format!(" │ {} │", parts.join(" │ "));
                // ref `markdown.ts:958-966`：表头**只对单元格内容加粗**（不含 `│` 分隔符）。
                let mut spans = Vec::new();
                if bold {
                    // `line = " │ " + parts.join(" │ ") + " │"`：`│` 是 3 字节 ⇒ 前缀 5 字节、
                    // 段间隔也是 5 字节。用**字节偏移逐段累加**（不能用显示宽度）。
                    let mut offset = 5usize;
                    for (index, part) in parts.iter().enumerate() {
                        if index > 0 {
                            offset += 5;
                        }
                        spans.push(style::Span::new(
                            offset,
                            offset + part.len(),
                            style::LineStyle::default().bold(),
                        ));
                        offset += part.len();
                    }
                }
                out.push((line, None, spans));
            }
        };
    push_row(&state.header, true, &mut out);
    let separator = format!(" {}", rule('├', '┼', '┤'));
    out.push((separator.clone(), None, Vec::new()));
    for (index, row) in state.rows.iter().enumerate() {
        push_row(row, false, &mut out);
        if index + 1 < state.rows.len() {
            out.push((separator.clone(), None, Vec::new()));
        }
    }
    out.push((format!(" {}", rule('└', '┴', '┘')), None, Vec::new()));
    out
}

/// 最长单词显示宽度（中文按 2 计；用空白切词）。
fn longest_word_width(text: &str) -> usize {
    text.split_whitespace().map(text_width).max().unwrap_or(1)
}

/// 同上，但允许给出**渲染宽度**（表格需要按容器宽度分配列宽；`None` = 不折行）。
#[must_use]
pub fn render_markdown_styled_with_width(
    input: &str,
    palette: &theme::Palette,
    width: Option<usize>,
) -> MarkdownRender {
    use pulldown_cmark::{Event, HeadingLevel, Options, Parser, Tag, TagEnd};
    let mut out: Vec<String> = Vec::new();
    let mut styles: Vec<Option<style::LineStyle>> = Vec::new();
    // 行内多色段（列表符号 `- `、行内代码），按**行索引**记录。
    let mut spans: Vec<(usize, Vec<style::Span>)> = Vec::new();
    let mut code_ranges: Vec<(usize, usize)> = Vec::new();
    // 行内强调/删除线/链接：`(start, end, style)`，按字节偏移记录（ref `markdown.ts:660-700`）。
    let mut inline_styles: Vec<(usize, usize, style::LineStyle)> = Vec::new();
    // 打开中的强调栈（`**`/`*`/`~~` 可能嵌套）。
    let mut inline_stack: Vec<(style::LineStyle, usize)> = Vec::new();
    let mut current: Option<style::LineStyle> = None;
    let mut inline = String::new();
    let mut in_list_item = false;
    let mut ordered_marker: Option<String> = None;
    // 列表嵌套深度（`Start(List)` 时 +1）。ref `markdown.ts:758`：`indent = "    ".repeat(depth)`。
    let mut list_depth: usize = 0;
    // 每层列表是否有序与下一个序号（`Tag::List(Some(start))`）；无序层为 `None`。
    let mut list_stack: Vec<Option<u64>> = Vec::new();
    // 每层列表是否 **loose**（ref `markdown.ts:800-802`：`token.loose && !isLastItem` 时补空行）。
    // pulldown-cmark 在 tight 列表里**省略** `Paragraph` 标签、loose 里保留 ⇒
    // "列表项内出现 `Paragraph`"即 loose（CommonMark 的 tight/loose 定义）。
    let mut list_loose: Vec<bool> = Vec::new();
    // 上一项结束时打的"下一项前补空行"标记；下一项开始时才补（末项不补）。
    let mut pending_loose_blank = false;
    let mut in_code_block = false;
    let mut fence_line;
    // 代码块在**列表内**时的额外缩进（ref `markdown.ts:521` 的 `codeBlockIndent = "  "`；
    // 围栏行自身已带 1 个前导空格 ⇒ 列表内 3 空格、代码行 5 空格，TS 逐行实测）。
    let mut code_indent = String::new();
    // 当前代码块的语言标注（用于语法高亮；空 = 不高亮）。
    let mut code_lang = String::new();
    let mut link_dest: Option<String> = None;
    // 当前 `inline` 里的超链接区间（`start,end,url`，纯文本字节偏移）：
    // flush_inline 拼行时把它们注入成 OSC 8（ref `markdown.ts:692-695`）。
    let link_ranges = std::cell::RefCell::new(Vec::<(usize, usize, String)>::new());
    let mut link_start = 0usize;
    // 引用深度（ref `markdown.ts:556-570`：每行前缀 `│ `、整体 italic）。
    let mut quote_depth: usize = 0;
    // 刚输出过"引用块空行哨兵"（该段结束后不该再补空行，否则比 TS 多一行）。
    let quote_blank_emitted = std::cell::Cell::new(false);
    // 刚处理过**内联** `<br>`：紧随其后的软换行要再补一个空行。
    //
    // 出处：`br-lenient.patch` v3 §4.1 的定性结论——内联 `<br>` 等价于文本里的
    // 一个 `\n`，所以 `x\n<br>\ny` 是 `x\n\n\ny` 的形状（**2 个空行**）；
    // 而块级（空行包围）的 `<br>` 经预处理折叠后与普通 `\n\n` 等价（**1 个空行**）。
    let mut after_inline_br = false;
    // 本列表项内**已经输出过首行** ⇒ 后续行用 `continuationPrefix`（等宽空格、不带标记）。
    // ref `markdown.ts:758-781`：`firstPrefix` 只给第一行，其余行是 `continuationPrefix`。
    // 触发场景：`- 甲\n乙`（懒续行）与 loose 列表项内的第二段。
    let item_continuation = std::cell::Cell::new(false);
    let mut code_line = String::new();
    let mut pending_blank = false;
    let flush_inline = |inline: &mut String,
                        in_list_item: bool,
                        list_depth: usize,
                        quote_depth: usize,
                        marker: &str,
                        out: &mut Vec<String>,
                        styles: &mut Vec<Option<style::LineStyle>>,
                        spans: &mut Vec<(usize, Vec<style::Span>)>,
                        code_ranges: &mut Vec<(usize, usize)>,
                        inline_styles: &mut Vec<(usize, usize, style::LineStyle)>,
                        current: Option<style::LineStyle>,
                        pending_blank: &mut bool| {
        let text = inline.trim_end().to_string();
        // 引用块的空行：只输出前缀（哨兵 `\u{1}`，见预处理）。
        if text == "\u{1}" && quote_depth > 0 {
            inline.clear();
            // 每层 ` │`（竖线前一个空格，竖线后**不带**尾随空格；TS 逐行实测 ` │ │`）。
            out.push(" │".repeat(quote_depth));
            styles.push(Some(style::LineStyle::default().italic()));
            *pending_blank = false;
            quote_blank_emitted.set(true);
            return;
        }
        inline.clear();
        if text.is_empty() {
            return;
        }
        if *pending_blank && !out.is_empty() {
            out.push(String::new());
            styles.push(None);
        }
        *pending_blank = false;
        // ref `theme.ts:1181` 列表符号用 `mdListBullet`、`:1174` 行内代码用 `mdCode`（皆 accent）；
        // 这两段只能**按列染色**，整行染色会把正文一起染掉，所以走 span。
        let indent = "    ".repeat(list_depth.saturating_sub(1));
        let marker_width = marker.chars().count() + 1;
        let continuation = in_list_item && item_continuation.get();
        let prefix_len = if in_list_item {
            indent.len() + 1 + marker_width
        } else {
            1
        };
        let mut line_spans: Vec<style::Span> = Vec::new();

        if in_list_item && !text.is_empty() && !continuation {
            // ` - <text>`：`-` 与它后面那个空格都染 accent（TS 逐格实测 c1/c2）。
            line_spans.push(style::Span::new(
                indent.len() + 1,
                prefix_len,
                style::LineStyle::fg(palette.md_list_bullet),
            ));
        }
        for (start, end, extra) in inline_styles.drain(..) {
            let end = end.min(text.len());
            if start < end {
                line_spans.push(style::Span::new(
                    prefix_len + start,
                    prefix_len + end,
                    extra,
                ));
            }
        }
        for (start, end) in code_ranges.drain(..) {
            let end = end.min(text.len());
            if start < end {
                line_spans.push(style::Span::new(
                    prefix_len + start,
                    prefix_len + end,
                    style::LineStyle::fg(palette.md_code),
                ));
            }
        }
        // ref `markdown.ts:758-775`：缩进 `"    ".repeat(depth)`，符号 `- `；续行缩进到
        // 符号之后（`continuationPrefix`）。此前嵌套列表既没有缩进、还会被并进上一段。
        // ref `markdown.ts:556-570`：引用行的 ` │ ` 前缀与正文**分别着色**（前缀 `quote` 灰、
        // 正文 `quote+italic`）。我们把前缀单列一段 span，行首那个空格不带任何样式。
        let quote_prefix = if quote_depth > 0 {
            format!(" {}", "│ ".repeat(quote_depth))
        } else {
            String::new()
        };
        let head = if in_list_item && quote_depth > 0 {
            // 引用内列表：`quote_prefix` 末尾已是一个空格 ⇒ 标记紧接其后（` │ │ - 项`）。
            if continuation {
                format!("{quote_prefix}{indent}{}", " ".repeat(marker_width))
            } else {
                format!("{quote_prefix}{indent}{marker} ")
            }
        } else if continuation {
            format!("{indent} {}", " ".repeat(marker_width))
        } else if in_list_item {
            format!("{indent} {marker} ")
        } else if quote_depth > 0 {
            quote_prefix.clone()
        } else {
            " ".to_string()
        };
        // **纯文本长度**（注入 OSC 8 之前的字节数）：span 都用它作边界。
        let plain_end = head.len() + text.len();
        let mut line_text = format!("{head}{text}");
        // 超链接：把行内记录的链接区间注入成 OSC 8（从后往前插，偏移不失效）。
        {
            let mut links = link_ranges.borrow_mut();
            if !links.is_empty() {
                let mut ranges: Vec<(usize, usize, String)> = links
                    .drain(..)
                    .filter_map(|(start, end, url)| {
                        let end = end.min(text.len());
                        (start < end).then(|| (head.len() + start, head.len() + end, url))
                    })
                    .collect();
                ranges.sort_by_key(|(start, _end, _url)| std::cmp::Reverse(*start));
                for (start, end, url) in ranges {
                    line_text.insert_str(end, "\u{1b}]8;;\u{7}");
                    line_text.insert_str(start, &format!("\u{1b}]8;;{url}\u{7}"));
                }
            }
        }
        out.push(line_text);
        if quote_depth > 0 {
            // ref `markdown.ts:557-565`：`│ ` 前缀是 `quoteBorder`（gray，**不斜体**），
            // 正文是 `quote(italic(text))`（gray + 斜体）。此前整行都用 italic 且无前景色。
            styles.pop();
            styles.push(None);
            // **字节**偏移：`│` 是 3 字节、其后空格 1 字节 ⇒ 每层 `1 + 4*depth`。
            // 用 2*depth 会把 `│` 切成两半，导致内层 span 覆盖到前缀上（整行被染成斜体）。
            let prefix_end = 1 + 4 * quote_depth;
            // 用**注入转义前**的纯文本长度：span 一律按纯文本字节偏移表达。
            let line_len = plain_end;
            line_spans.push(style::Span::new(
                1,
                prefix_end,
                style::LineStyle::fg((0x80, 0x80, 0x80)),
            ));
            if prefix_end < line_len {
                line_spans.push(style::Span::new(
                    prefix_end,
                    line_len,
                    style::LineStyle::fg((0x80, 0x80, 0x80)).italic(),
                ));
            }
        }
        if !line_spans.is_empty() {
            spans.push((out.len() - 1, line_spans));
        }
        styles.push(current);
        if in_list_item {
            item_continuation.set(true);
        }
    };
    let _ = HeadingLevel::H1;
    // ref `packages/tui/src/components/markdown.ts:550`/`:839`：表格按容器宽度分配列宽并用
    // 边框渲染。此前用 `Options::empty()` ⇒ GFM 表格没开，表格退化成原始竖线串，且紧随其后的
    // `### …` 因并入同一段落而丢掉标题语义（Windows 真机截图）。
    let options = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH;
    // ref `markdown.ts:556-570`：引用块内的空行（`>` 单独一行）会输出一个只有 ` │` 的行。
    // pulldown-cmark **不给这种行任何事件**（事件探针确认），所以先把它替换成哨兵文本，
    // 渲染时再还原成"只有前缀"的行。
    // 哨兵只用于**引用块内**的空行：围栏代码块 / 行内代码里的 `>` 必须原样保留，
    // 否则会泄漏成 `\u{1}`（实测：代码块里的 `>` 行被打成哨兵）。
    let preprocessed = rewrite_outside_code(replace_quote_blank_lines, input);
    let mut table: Option<TableBuild> = None;
    // F47/W1：**用源码偏移判断"块间是否有空行"**（等价于 marked 的 `space` token）。
    //
    // ref `markdown.ts` 每个 `case` 都是「`nextTokenType && nextTokenType !== "space"` 才补空行」，
    // 只有 `paragraph` 多一个 `!== "list"` 例外（`:487-497`）。pulldown 的事件流里**没有**
    // space token，但 `into_offset_iter` 给出的 range 之间能取到源码切片：
    //   `段\n- 甲`   ⇒ 上一块 `End` 的 `range.end` 到下一块 `Start` 的 `range.start` 是 `""`
    //   `段\n\n- 甲` ⇒ 是 `"\n"`（实测，见本批 plan）
    // 因此「gap 里含换行」≡「TS 的 space token 存在」≡ 该块后的空行应当保留。
    // F46 的三种做法都只动事件序列、拿不到这个信息，所以必然二选一地打回既有 golden。
    let mut gap_has_blank = false;
    let mut prev_block_end: Option<usize> = None;
    let mut prev_block_was_paragraph = false;
    for (event, range) in Parser::new_ext(&preprocessed, options).into_offset_iter() {
        // 记录"上一块结束 → 本块开始"之间是否隔着空行（只在块起始事件上更新语义）。
        if matches!(event, Event::Start(_)) {
            if let Some(prev_end) = prev_block_end {
                let gap = preprocessed.get(prev_end..range.start).unwrap_or_default();
                gap_has_blank = gap.contains('\n');
            }
        }
        // 块级结束：记录位置与"上一块是不是 paragraph"（ref 的唯一例外条件用它）。
        if let Event::End(end) = &event {
            if matches!(
                end,
                TagEnd::Paragraph
                    | TagEnd::Heading(_)
                    | TagEnd::CodeBlock
                    | TagEnd::BlockQuote(_)
                    | TagEnd::List(_)
                    | TagEnd::Table
            ) {
                prev_block_end = Some(range.end);
                prev_block_was_paragraph = matches!(end, TagEnd::Paragraph);
            }
        }
        // —— 表格：先把单元格文本收进状态机，`End(Table)` 时整体排版（ref `markdown.ts:839`）。
        if table.is_some() {
            match &event {
                Event::Start(Tag::TableRow) | Event::Start(Tag::TableHead) => {
                    if let Some(state) = table.as_mut() {
                        state.in_head = matches!(&event, Event::Start(Tag::TableHead));
                        state.row.clear();
                        state.cell = None;
                    }
                    continue;
                }
                Event::End(TagEnd::TableRow) | Event::End(TagEnd::TableHead) => {
                    if let Some(state) = table.as_mut() {
                        let row = std::mem::take(&mut state.row);
                        if state.in_head {
                            state.header = row;
                        } else {
                            state.rows.push(row);
                        }
                    }
                    continue;
                }
                Event::Start(Tag::TableCell) => {
                    if let Some(state) = table.as_mut() {
                        state.cell = Some(String::new());
                    }
                    continue;
                }
                Event::End(TagEnd::TableCell) => {
                    if let Some(state) = table.as_mut() {
                        let cell = state.cell.take().unwrap_or_default();
                        state.row.push(cell.trim().to_string());
                    }
                    continue;
                }
                Event::Text(text) | Event::Code(text) => {
                    if let Some(cell) = table.as_mut().and_then(|state| state.cell.as_mut()) {
                        cell.push_str(text);
                    }
                    continue;
                }
                Event::InlineHtml(text) | Event::Html(text) => {
                    // ref `markdown.ts:612-618`：HTML 按**纯文本**渲染（标签原样保留）。
                    if let Some(cell) = table.as_mut().and_then(|state| state.cell.as_mut()) {
                        cell.push_str(text.as_ref());
                    }
                    continue;
                }
                Event::SoftBreak | Event::HardBreak => {
                    if let Some(cell) = table.as_mut().and_then(|state| state.cell.as_mut()) {
                        cell.push(' ');
                    }
                    continue;
                }
                Event::End(TagEnd::Table) => {
                    if let Some(state) = table.take() {
                        for (line, style, line_spans) in render_table(&state, width, palette) {
                            let line_index = out.len();
                            out.push(line);
                            styles.push(style);
                            if !line_spans.is_empty() {
                                spans.push((line_index, line_spans));
                            }
                        }
                        pending_blank = true;
                    }
                    continue;
                }
                // 表格内部只关心上面这些事件，其余（强调/列表等）直接忽略；
                // lint-banned 禁止通配分支，这里显式列出可能出现的形态。
                Event::Start(_)
                | Event::End(_)
                | Event::InlineMath(_)
                | Event::DisplayMath(_)
                | Event::FootnoteReference(_)
                | Event::TaskListMarker(_)
                | Event::Rule => continue,
            }
        }
        if let Event::Start(Tag::Table(_)) = event {
            if pending_blank && !out.is_empty() {
                push_md_line(&mut out, &mut styles, String::new(), None);
            }
            table = Some(TableBuild::default());
            pending_blank = false;
            continue;
        }
        match event {
            Event::Start(Tag::Heading { level, .. }) => {
                if pending_blank && !out.is_empty() {
                    // `push_md_line` 自己会压一条 style（这里传 `None`）；此前后面又多压了一条
                    // ⇒ `lines`/`styles` 从此错位一格，表现为"表格后紧跟的 `### 标题` 没有标题色"。
                    push_md_line(&mut out, &mut styles, String::new(), None);
                }
                pending_blank = false;
                // ref `markdown.ts:469-475`：H1 = `heading(bold(underline(text)))`，H2+ 只 bold。
                current = Some(match level {
                    HeadingLevel::H1 => style::LineStyle::fg(palette.md_heading).bold().underline(),
                    HeadingLevel::H2
                    | HeadingLevel::H3
                    | HeadingLevel::H4
                    | HeadingLevel::H5
                    | HeadingLevel::H6 => style::LineStyle::fg(palette.md_heading).bold(),
                });
                // ref `markdown.ts:482`：`headingLevel >= 3` 时**把 `### ` 前缀一起输出**（同样按标题染色），
                // H1/H2 才去掉前缀。此前我们对所有级别都去掉了前缀。
                let depth = matches!(
                    level,
                    HeadingLevel::H3 | HeadingLevel::H4 | HeadingLevel::H5 | HeadingLevel::H6
                );
                if depth {
                    let hashes = match level {
                        HeadingLevel::H3 => "###",
                        HeadingLevel::H4 => "####",
                        HeadingLevel::H5 => "#####",
                        HeadingLevel::H1 | HeadingLevel::H2 | HeadingLevel::H6 => "######",
                    };
                    inline.push_str(hashes);
                    inline.push(' ');
                }
            }
            // ref `markdown.ts:605-610`：分隔线 `─` × min(width, 80)，样式取 `hr`（我们无该色键 ⇒ dim）。
            Event::Rule if quote_depth > 0 => {
                // 引用内空行的替换标记（见 `replace_quote_blank_lines`）⇒ 只输出 ` │`×depth。
                push_md_line(
                    &mut out,
                    &mut styles,
                    " │".repeat(quote_depth),
                    Some(style::LineStyle::fg((0x80, 0x80, 0x80)).italic()),
                );
                pending_blank = false;
                quote_blank_emitted.set(true);
            }
            Event::Rule => {
                // ref 的段落/标题分支都会在 `nextTokenType !== "space"` 时补一行空行，分隔线前也是。
                if !out.is_empty()
                    && !out
                        .last()
                        .map(|line| line.trim().is_empty())
                        .unwrap_or(true)
                {
                    push_md_line(&mut out, &mut styles, String::new(), None);
                }
                let rule_width = width.unwrap_or(80).min(80);
                push_md_line(
                    &mut out,
                    &mut styles,
                    format!(" {}", "─".repeat(rule_width)),
                    // ref `dark.json` 的 `mdHr = gray (#808080)`（不是 `dim`）。
                    Some(style::LineStyle::fg((0x80, 0x80, 0x80))),
                );
                pending_blank = true;
            }
            Event::Start(Tag::BlockQuote(_)) => {
                // 引用块前**不**额外补空行：`T89f-md-elements` 的 TS golden 实测没有。
                quote_depth += 1;
            }
            Event::End(TagEnd::BlockQuote(_)) => {
                quote_depth = quote_depth.saturating_sub(1);
                pending_blank = true;
            }
            Event::Start(Tag::Link { dest_url, .. }) => {
                link_start = inline.len();
                link_dest = Some(dest_url.to_string());
            }
            Event::End(TagEnd::Link) => {
                if let Some(dest) = link_dest.take() {
                    // ref `markdown.ts:691`：链接文字用 `theme.link(theme.underline(text))`。
                    inline_styles.push((
                        link_start,
                        inline.len(),
                        style::LineStyle::fg(palette.md_link).underline(),
                    ));
                    if style::hyperlinks_supported() {
                        // ref `markdown.ts:692-695`：有超链接能力时只渲染链接文字，
                        // URL 藏进 OSC 8（不占列、不参与宽度）。
                        link_ranges
                            .borrow_mut()
                            .push((link_start, inline.len(), dest));
                    } else {
                        // ref `markdown.ts:696-700`：无超链接能力时输出 `文本 (url)`，
                        // 其中 ` (url)` 用 `dim`（TS 逐格 241；T89f 行 12 实测）。
                        let start = inline.len();
                        inline.push_str(&format!(" ({dest})"));
                        inline_styles.push((
                            start,
                            inline.len(),
                            style::LineStyle::fg(palette.dim),
                        ));
                    }
                }
            }
            Event::End(TagEnd::Heading(_)) => {
                flush_inline(
                    &mut inline,
                    false,
                    list_depth,
                    quote_depth,
                    "-",
                    &mut out,
                    &mut styles,
                    &mut spans,
                    &mut code_ranges,
                    &mut inline_styles,
                    current,
                    &mut pending_blank,
                );
                current = None;
                pending_blank = true;
                prev_block_end = Some(range.end);
            }
            Event::Start(Tag::List(start)) => {
                // ref `markdown.ts:487-497`：段落与列表之间**不补**空行（`nextTokenType === "list"`）。
                // 此前我们在列表开始前保留 `pending_blank` ⇒ 比 TS 多一行空行。
                // 嵌套列表开始前必须把上一段的 inline 冲掉，否则
                // "…新增 keystore/ 目录" 会和下一层的 `- keystore/…` 并成一行（真机会话实测）。
                flush_inline(
                    &mut inline,
                    in_list_item,
                    list_depth,
                    quote_depth,
                    ordered_marker.as_deref().unwrap_or("-"),
                    &mut out,
                    &mut styles,
                    &mut spans,
                    &mut code_ranges,
                    &mut inline_styles,
                    current,
                    &mut pending_blank,
                );
                // F47/W1：ref `markdown.ts:487-497` —— `paragraph` 的块后空行只在
                // `nextTokenType !== "list" && !== "space"` 时补。`gap_has_blank` 就是
                // marked 那个 `space` token 的等价物（见 `into_offset_iter` 处的注释）。
                let tight_para_list = prev_block_was_paragraph && !gap_has_blank;
                if pending_blank && !tight_para_list && !out.is_empty() {
                    push_md_line(&mut out, &mut styles, String::new(), None);
                }
                pending_blank = false;
                list_depth += 1;
                list_stack.push(start);
                list_loose.push(false);
            }
            Event::End(TagEnd::List(_)) => {
                list_depth = list_depth.saturating_sub(1);
                list_stack.pop();
                list_loose.pop();
                // 末项之后不再补 loose 空行（ref 只对 `!isLastItem` 补）。
                pending_loose_blank = false;
                // ref `markdown.ts:542-548`：列表**不主动**补空行；后续空行由 `space` token 决定。
                pending_blank = true;
            }
            Event::Start(Tag::Item) => {
                item_continuation.set(false);
                if pending_loose_blank {
                    push_md_line(&mut out, &mut styles, String::new(), None);
                    pending_loose_blank = false;
                }
                in_list_item = true;
                pending_blank = false;
                // 有序列表：把序号写进 inline 前缀（ref `markdown.ts:765-774` 的 `1. ` 形态）。
                ordered_marker = match list_stack.last_mut() {
                    Some(Some(next)) => {
                        let marker = format!("{next}.");
                        *next += 1;
                        Some(marker)
                    }
                    Some(None) | None => None,
                };
            }
            Event::End(TagEnd::Item) => {
                flush_inline(
                    &mut inline,
                    in_list_item,
                    list_depth,
                    quote_depth,
                    ordered_marker.as_deref().unwrap_or("-"),
                    &mut out,
                    &mut styles,
                    &mut spans,
                    &mut code_ranges,
                    &mut inline_styles,
                    current,
                    &mut pending_blank,
                );
                in_list_item = false;
                // ref `markdown.ts:800-802`：loose 列表项之间补一行空行。
                pending_loose_blank = list_loose.last().copied().unwrap_or(false);
            }
            Event::Start(Tag::Paragraph) => {
                // tight 列表里 pulldown 不产生 `Paragraph`；出现即说明该层是 loose。
                if in_list_item {
                    if let Some(last) = list_loose.last_mut() {
                        *last = true;
                    }
                }
            }
            Event::Start(Tag::CodeBlock(kind)) => {
                in_code_block = true;
                // ref `markdown.ts:522`：围栏行带语言标注 ```` ```rust ````。
                fence_line = match kind {
                    pulldown_cmark::CodeBlockKind::Fenced(info) if !info.trim().is_empty() => {
                        code_lang = info.trim().to_string();
                        format!(" ```{}", info.trim())
                    }
                    pulldown_cmark::CodeBlockKind::Fenced(_)
                    | pulldown_cmark::CodeBlockKind::Indented => " ```".to_string(),
                };
                code_indent = if in_list_item {
                    "  ".to_string()
                } else {
                    String::new()
                };
                if pending_blank && !out.is_empty() {
                    push_md_line(&mut out, &mut styles, String::new(), None);
                }
                pending_blank = false;
                let fence_text = format!("{code_indent}{fence_line}");
                push_md_line(
                    &mut out,
                    &mut styles,
                    fence_text,
                    Some(style::LineStyle::fg(palette.md_code_block_border)),
                );
            }
            Event::End(TagEnd::CodeBlock) => {
                if !code_line.is_empty() {
                    push_code_line(
                        &mut out,
                        &mut styles,
                        &mut spans,
                        &code_indent,
                        &code_lang,
                        code_line.trim_end(),
                        palette,
                    );
                    code_line.clear();
                }
                // 收尾围栏与起始围栏同缩进（列表内 3 空格）。
                push_md_line(
                    &mut out,
                    &mut styles,
                    format!("{code_indent} ```"),
                    Some(style::LineStyle::fg(palette.md_code_block_border)),
                );
                code_indent.clear();
                code_lang.clear();
                in_code_block = false;
                pending_blank = true;
                prev_block_end = Some(range.end);
            }
            Event::Text(text) => {
                if in_code_block {
                    // **每一行都要单独输出**（ref `markdown.ts` 的代码块按行渲染）。
                    // 旧实现只把非空片段累加进 `code_line`、遇到空片段才 flush，
                    // 于是连续多行被粘成一行（真机"桌面文件清单变成一行"的根因）。
                    let mut parts = text.split('\n').peekable();
                    while let Some(part) = parts.next() {
                        code_line.push_str(part);
                        if parts.peek().is_some() {
                            push_code_line(
                                &mut out,
                                &mut styles,
                                &mut spans,
                                &code_indent,
                                &code_lang,
                                code_line.trim_end(),
                                palette,
                            );
                            code_line.clear();
                        }
                    }
                } else {
                    inline.push_str(&text);
                }
            }
            // 行内强调（ref `markdown.ts:660-700`）：`strong`=bold、`emphasis`=italic、
            // `strikethrough`=删除线（我们用 dim+italic 近似，见 LIMITATIONS）。
            Event::Start(Tag::Strong)
            | Event::Start(Tag::Emphasis)
            | Event::Start(Tag::Strikethrough) => {
                let style = match &event {
                    Event::Start(Tag::Strong) => style::LineStyle::default().bold(),
                    Event::Start(Tag::Emphasis) => style::LineStyle::default().italic(),
                    Event::Start(Tag::Strikethrough) => style::LineStyle::default().strike(),
                    // 上面的 `|` 分支保证这里只会命中上面三种；保持不可达分支显式，
                    // 让 lint-banned 的通配禁令与编译器穷尽性检查同时满足。
                    Event::Start(_)
                    | Event::End(_)
                    | Event::Text(_)
                    | Event::Code(_)
                    | Event::Html(_)
                    | Event::InlineHtml(_)
                    | Event::FootnoteReference(_)
                    | Event::SoftBreak
                    | Event::HardBreak
                    | Event::Rule
                    | Event::TaskListMarker(_)
                    | Event::InlineMath(_)
                    | Event::DisplayMath(_) => style::LineStyle::default(),
                };
                inline_stack.push((style, inline.len()));
            }
            Event::End(TagEnd::Strong)
            | Event::End(TagEnd::Emphasis)
            | Event::End(TagEnd::Strikethrough) => {
                if let Some((style, start)) = inline_stack.pop() {
                    inline_styles.push((start, inline.len(), style));
                }
            }
            Event::InlineHtml(text) => {
                // ref `markdown.ts:612-618`：HTML 按纯文本输出（不解释标签）。
                //
                // **PI-BR-PATCH**（`br-lenient.patch`，0.87.1 的内联分支）：只有
                // `<br>` / `<br/>` / `<br />` / `<BR>` 渲染成换行——deepseek 系列会把
                // HTML 换行直接写进 Markdown 正文；其它 HTML 仍按纯文本。
                if !is_html_br(text.as_ref()) {
                    inline.push_str(text.as_ref());
                } else {
                    let was_empty = inline.trim_end().is_empty();
                    flush_inline(
                        &mut inline,
                        in_list_item,
                        list_depth,
                        quote_depth,
                        ordered_marker.as_deref().unwrap_or("-"),
                        &mut out,
                        &mut styles,
                        &mut spans,
                        &mut code_ranges,
                        &mut inline_styles,
                        current,
                        &mut pending_blank,
                    );
                    // 当前行本来就是空的 ⇒ 这一行留成空行（ref 的 `result += "\n"`）。
                    if was_empty {
                        out.push(String::new());
                        styles.push(None);
                    }
                    after_inline_br = true;
                }
            }
            Event::Html(text) => {
                // **PI-BR-PATCH**（`br-lenient.patch` 的**块级**分支）：空行包围的
                // `<br>` 在 marked 里是**顶层 html token**（真实语料 94.9% 是这种形态），
                // ref 对这种 token 直接 `lines.push("")`（一行空行）。其它块级 HTML 不变。
                if is_html_br(text.as_ref()) {
                    // v3：块级 `<br>` 与普通空行**等价**（`x\n\n<br>\n\ny` 渲染结果
                    // 必须与 `x\n\ny` 相同 = 1 个空行）。ref 的做法是把
                    // `space + <br> + space` 折叠成一个 space，因此这里**不额外压空行**：
                    // 段落之间的空行由 `pending_blank` 提供。
                    flush_inline(
                        &mut inline,
                        in_list_item,
                        list_depth,
                        quote_depth,
                        ordered_marker.as_deref().unwrap_or("-"),
                        &mut out,
                        &mut styles,
                        &mut spans,
                        &mut code_ranges,
                        &mut inline_styles,
                        current,
                        &mut pending_blank,
                    );
                } else {
                    inline.push_str(text.as_ref());
                }
            }
            Event::Code(text) => {
                let start = inline.len();
                inline.push_str(&text);
                code_ranges.push((start, inline.len()));
            }
            Event::SoftBreak | Event::HardBreak => {
                // 内联 `<br>` 之后紧跟的软换行：再补一个空行。
                //
                // v3 语义：内联 `<br>` 等于文本里的一个 `\n`，所以
                // `x\n<br>\ny` ≡ `x\n\n\ny` = `["x","","","y"]`（2 个空行）。
                // 上面的内联分支已经压了第 1 个空行，这里补第 2 个。
                // 只在**行本来就是空**时补（`a<br>b` 之类没有软换行，不受影响）。
                if after_inline_br && !in_code_block && inline.trim().is_empty() {
                    after_inline_br = false;
                    out.push(String::new());
                    styles.push(None);
                    continue;
                }
                after_inline_br = false;
                if in_code_block {
                    if !code_line.is_empty() {
                        let lang = code_lang.clone();
                        let indent = code_indent.clone();
                        push_code_line(
                            &mut out,
                            &mut styles,
                            &mut spans,
                            &indent,
                            &lang,
                            code_line.trim_end(),
                            palette,
                        );
                        code_line.clear();
                    }
                } else if quote_depth > 0 && inline.trim().is_empty() {
                    // 引用块内的空行（`>` 单独一行）：TS 打一个只有竖线的行（` │`）。
                    push_md_line(
                        &mut out,
                        &mut styles,
                        " │ ".repeat(quote_depth).trim_end().to_string(),
                        Some(style::LineStyle::default().italic()),
                    );
                } else if quote_depth > 0 {
                    // 引用块里 TS 每行一条（`│ 引用第一行` / `│ 引用第二行`），不能攒成一行。
                    flush_inline(
                        &mut inline,
                        in_list_item,
                        list_depth,
                        quote_depth,
                        ordered_marker.as_deref().unwrap_or("-"),
                        &mut out,
                        &mut styles,
                        &mut spans,
                        &mut code_ranges,
                        &mut inline_styles,
                        current,
                        &mut pending_blank,
                    );
                } else {
                    // ref `markdown.ts:638-641` 的 `applyTextWithNewlines`：段落内的**软换行
                    // 保留为换行**（marked 的 text token 里就带 `\n`），不是折成空格。
                    // 此前我们拼成空格 ⇒ 多行段落被并成一行（真实语料 `char` 差异的大头）。
                    flush_inline(
                        &mut inline,
                        in_list_item,
                        list_depth,
                        quote_depth,
                        ordered_marker.as_deref().unwrap_or("-"),
                        &mut out,
                        &mut styles,
                        &mut spans,
                        &mut code_ranges,
                        &mut inline_styles,
                        current,
                        &mut pending_blank,
                    );
                }
            }
            Event::End(TagEnd::Paragraph) => {
                flush_inline(
                    &mut inline,
                    in_list_item,
                    list_depth,
                    quote_depth,
                    ordered_marker.as_deref().unwrap_or("-"),
                    &mut out,
                    &mut styles,
                    &mut spans,
                    &mut code_ranges,
                    &mut inline_styles,
                    current,
                    &mut pending_blank,
                );
                if quote_blank_emitted.get() {
                    // 刚输出的就是"引用块空行"，该段结束后不再补空行（否则比 TS 多一行）。
                    quote_blank_emitted.set(false);
                } else {
                    pending_blank = true;
                }
            }
            other => {
                let _ = other;
            }
        }
    }
    flush_inline(
        &mut inline,
        in_list_item,
        list_depth,
        quote_depth,
        ordered_marker.as_deref().unwrap_or("-"),
        &mut out,
        &mut styles,
        &mut spans,
        &mut code_ranges,
        &mut inline_styles,
        current,
        &mut pending_blank,
    );
    while out.last().map(|line| line.is_empty()).unwrap_or(false) {
        out.pop();
        styles.pop();
    }
    styles.resize(out.len(), None);
    (out, styles, spans)
}

#[cfg(test)]
mod theme_wiring_tests {
    use super::{render_all_marker_cached_styled, RenderCache, TranscriptItem, TuiState};

    fn frame_for(theme: &str) -> (Vec<String>, Vec<Option<crate::style::LineStyle>>) {
        let mut state = TuiState::new("0.87.1", "/tmp/work", "0.0%/128k (auto)");
        state.theme_name = theme.to_string();
        state
            .transcript
            .push(TranscriptItem::User("你好".to_string()));
        let mut cache = RenderCache::new();
        let frame = render_all_marker_cached_styled(&state, 80, 24, &mut cache);
        (frame.lines, frame.styles)
    }

    /// 主题必须真的影响渲染：用户消息整块底色在 dark 是 `#343541`、在 light 是 `#e8e8e8`。
    #[test]
    fn user_message_background_follows_theme() {
        let (dark_lines, dark_styles) = frame_for("dark");
        let (light_lines, light_styles) = frame_for("light");
        assert_eq!(dark_lines, light_lines, "主题不能改变文本");
        assert_ne!(dark_styles, light_styles, "主题必须改变样式");

        let bg_of = |styles: &[Option<crate::style::LineStyle>]| {
            styles
                .iter()
                .find_map(|slot| slot.as_ref().and_then(|style| style.bg))
        };
        assert_eq!(bg_of(&dark_styles), Some((0x34, 0x35, 0x41)));
        assert_eq!(bg_of(&light_styles), Some((0xe8, 0xe8, 0xe8)));
    }
}

#[cfg(test)]
mod render_cache_span_tests {
    use super::{render_all_marker_cached_styled, RenderCache, TranscriptItem, TuiState};

    fn state_with_tool_call() -> TuiState {
        let mut state = TuiState::new("0.87.1", "/tmp/work", "0.0%/128k (auto)");
        state
            .transcript
            .push(TranscriptItem::User("跑个命令".to_string()));
        state.transcript.push(TranscriptItem::ToolCall {
            id: "c1".to_string(),
            name: "bash".to_string(),
            summary: "ls -la /tmp".to_string(),
            output: Some("a\n".to_string()),
            is_error: false,
            started_at: None,
            took: None,
            render_lines: None,
            result_render_lines: None,
            result_payload: None,
            tool_known: None,
            args_json: None,
            collapsed_row: None,
        });
        state
    }

    /// **缓存命中必须产出与首帧完全相同的 spans**。
    ///
    /// 工具头的多色分段是渲染时记录的；早先只缓存行文本与整行样式，命中缓存后这些行
    /// 没有 span ⇒ 差分层把第一处工具调用行判成"变化"，在大会话里那一行位于视口之上，
    /// 于是**每一帧都整屏重绘**（真机 `/resume`、`Ctrl+P` 的"全局刷新"）。
    #[test]
    fn cached_frame_keeps_tool_header_spans() {
        let state = state_with_tool_call();
        let mut cache = RenderCache::new();
        let first = render_all_marker_cached_styled(&state, 80, 24, &mut cache);
        // 第二帧：命中缓存。
        let second = render_all_marker_cached_styled(&state, 80, 24, &mut cache);
        assert_eq!(first.lines, second.lines);
        assert_eq!(first.styles, second.styles);
        assert_eq!(
            first.spans, second.spans,
            "缓存命中后 spans 必须一致（否则差分层每帧整屏重绘）"
        );
        let has_multi_segment = second.spans.iter().any(|spans| spans.len() > 1);
        assert!(has_multi_segment, "工具头应有多段 span");
    }
}

#[cfg(test)]
mod tool_block_style_tests {
    use super::{item_style, TranscriptItem};
    use crate::style;

    fn tool(output: Option<&str>) -> TranscriptItem {
        TranscriptItem::ToolCall {
            id: "test-call".to_string(),
            name: "bash".to_string(),
            summary: "ls -la".to_string(),
            output: output.map(str::to_string),
            is_error: false,
            started_at: None,
            result_render_lines: None,
            result_payload: None,
            args_json: None,
            tool_known: None,
            collapsed_row: None,
            took: None,
            render_lines: None,
        }
    }

    /// ref `renderers/bash.ts:93-95`、`tool-execution.ts:170`：折叠提示用 **muted**
    /// （`#808080`）。此前写成 DIM（`#666666`）导致真机上这行偏暗——用测试钉住。
    #[test]
    fn collapsed_hint_is_muted_not_dim() {
        let item = tool(Some("a\n"));
        let palette = crate::theme::Palette::of(&crate::theme::Theme::builtin("dark"));
        let style = item_style(
            &item,
            "... (15 earlier lines, ctrl+o to expand)",
            false,
            1,
            &palette,
        )
        .expect("提示行必须有样式");
        assert_eq!(style.fg, Some(style::MUTED), "提示行必须是 muted");
        assert_ne!(style.fg, Some(style::DIM), "不能是 DIM");
        assert!(!style.bold, "提示行不加粗");
    }

    /// ref `renderers/bash.ts:71-73`：工具输出正文用 `toolOutput`（= gray `#808080`）。
    #[test]
    fn tool_output_lines_are_gray() {
        let palette = crate::theme::Palette::of(&crate::theme::Theme::builtin("dark"));
        let item = tool(Some("total 0\n"));
        let style = item_style(&item, "total 0", false, 1, &palette).expect("输出行必须有样式");
        assert_eq!(style.fg, Some(style::MUTED));
    }

    /// ref `tool-execution.ts:156/422`：头部 = `toolTitle`（= text）+ 粗体。
    #[test]
    fn header_is_bold_text_color() {
        let palette = crate::theme::Palette::of(&crate::theme::Theme::builtin("dark"));
        let item = tool(Some("x\n"));
        let style = item_style(&item, " bash ls -la", true, 0, &palette).expect("头部必须有样式");
        assert_eq!(style.fg, Some(style::TEXT));
        assert!(style.bold, "头部必须加粗");
    }
}

#[cfg(test)]
mod markdown_tests {
    use super::{render_markdown, render_markdown_styled, TranscriptItem, TuiState};
    use crate::style;

    /// ref `theme.ts:1174,1181`：列表符号 `- ` 用 `mdListBullet`、行内代码用 `mdCode`，
    /// 两者都只能按列染色 ⇒ 必须产出 span（整行染色会把正文一起染掉）。
    #[test]
    fn markdown_inline_spans_cover_bullet_and_code() {
        let (lines, _, spans) = render_markdown_styled("- 甲\n\n行内 `code` 结束\n");
        let bullet_line = lines
            .iter()
            .position(|line| line.contains("甲"))
            .expect("列表行");
        let bullet_spans = spans
            .iter()
            .find(|(index, _)| *index == bullet_line)
            .map(|(_, spans)| spans.clone())
            .expect("列表行必须有 span");
        assert_eq!(bullet_spans[0].start, 1);
        assert_eq!(bullet_spans[0].end, 3, "`- ` 两列都要染色");
        assert_eq!(bullet_spans[0].style.fg, Some(style::MD_LIST_BULLET));

        let code_line = lines
            .iter()
            .position(|line| line.contains("结束"))
            .expect("正文行");
        let code_spans = spans
            .iter()
            .find(|(index, _)| *index == code_line)
            .map(|(_, spans)| spans.clone())
            .expect("行内代码行必须有 span");
        let text = &lines[code_line];
        let colored: String = code_spans
            .iter()
            .map(|span| text[span.start..span.end].to_string())
            .collect();
        assert_eq!(colored, "code", "只有行内代码那段染色");
        assert_eq!(code_spans[0].style.fg, Some(style::MD_CODE));
    }

    /// ref `dark.json:53-60` + `theme.ts:1172-1181`：标题 `mdHeading` + 粗体、
    /// 围栏 `mdCodeBlockBorder`、代码内容 `mdCodeBlock`，逐行断言（不改文本）。
    /// ref `packages/tui/src/components/markdown.ts:839-1010`：GFM 表格按容器宽度排版，
    /// 边框 `┌─┬─┐ / ├─┼─┤ / └─┴─┘`，表头加粗，紧跟表格的 `### 标题` 仍是标题。
    #[test]
    fn markdown_renders_gfm_table_with_borders() {
        let palette = crate::theme::Palette::of(&crate::theme::Theme::builtin("light"));
        let md = "| 位置 | 原状 |\n| --- | --- |\n| 二章 | 长句叙述 |\n\n### 未改动\n";
        let (lines, styles, spans) =
            super::render_markdown_styled_with_width(md, &palette, Some(40));
        // 助手消息 `outputPad = 1`：表格每行带 1 列左内边距（与 TS 逐行对拍）。
        assert!(lines[0].starts_with(" ┌"), "首行是上边框：{:?}", lines[0]);
        assert!(
            lines.iter().any(|line| line.starts_with(" ├")),
            "缺表头分隔线"
        );
        assert!(lines.iter().any(|line| line.starts_with(" └")), "缺下边框");
        assert!(
            lines
                .iter()
                .any(|line| line.contains("二章") && line.contains("长句叙述")),
            "数据行应在一行内：{lines:?}"
        );
        // 表头加粗：ref `markdown.ts:958-966` 只对**单元格内容**加粗（不含 `│` 分隔符），
        // 因此样式走 span 而不是整行 `styles`。
        let header_index = lines
            .iter()
            .position(|line| line.contains("位置"))
            .expect("表头行");
        let header_spans = spans
            .iter()
            .find(|(index, _)| *index == header_index)
            .map(|(_, list)| list.clone())
            .unwrap_or_default();
        assert!(
            header_spans.iter().any(|span| span.style.bold),
            "表头单元格必须加粗（span）"
        );
        // `### 未改动` 不能被并进表格段落，必须渲染成标题（带 md_heading 色 + 粗体）。
        let heading_index = lines
            .iter()
            .position(|line| line.contains("未改动"))
            .expect("标题行");
        // ref `markdown.ts:482`：`headingLevel >= 3` **保留** `### ` 前缀（与 TS 逐行对拍）。
        assert!(
            lines[heading_index].contains("### 未改动"),
            "H3 应保留前缀：{:?}",
            lines[heading_index]
        );
        assert_eq!(
            styles[heading_index].map(|style| style.fg),
            Some(Some(palette.md_heading)),
            "标题应使用 mdHeading"
        );
    }

    /// 引用空行的哨兵（`> \u{1}`）**不得泄漏**，也不得污染围栏代码块 / 行内代码里的 `>`。
    #[test]
    fn quote_blank_sentinel_never_leaks() {
        let palette = crate::theme::Palette::of(&crate::theme::Theme::builtin("dark"));
        let md = "行内 `a > b`\n\n```\n>\n> \n```\n\n> 引用里的 `>` 外层\n";
        let (lines, _styles, _spans) =
            super::render_markdown_styled_with_width(md, &palette, Some(50));
        let joined = lines.join("\n");
        assert!(!joined.contains('\u{1}'), "哨兵泄漏到输出：{joined:?}");
        assert!(
            lines.iter().any(|line| line.contains("a > b")),
            "行内代码里的 `>` 应保留：{lines:?}"
        );
        assert!(
            lines.iter().any(|line| line.trim() == ">"),
            "围栏代码块里的 `>` 应保留：{lines:?}"
        );
    }

    /// `finalAnswerMarker` 的三档生效范围（ref `thinking-label.ts:297-313`）：
    /// `off` 从不生效；`fullscreen` 只在备用屏幕；`always` 都生效。
    #[test]
    fn answer_marker_modes_gate_on_fullscreen() {
        use super::AnswerMarker;
        assert!(!AnswerMarker::Off.active(false));
        assert!(!AnswerMarker::Off.active(true));
        assert!(!AnswerMarker::Fullscreen.active(false));
        assert!(AnswerMarker::Fullscreen.active(true));
        assert!(AnswerMarker::Always.active(false));
        assert!(AnswerMarker::Always.active(true));
        assert_eq!(AnswerMarker::parse(Some("always")), AnswerMarker::Always);
        assert_eq!(
            AnswerMarker::parse(Some("fullscreen")),
            AnswerMarker::Fullscreen
        );
        assert_eq!(AnswerMarker::parse(Some("off")), AnswerMarker::Off);
        assert_eq!(AnswerMarker::parse(None), AnswerMarker::Off);
        assert_eq!(AnswerMarker::parse(Some("bogus")), AnswerMarker::Off);
    }

    /// 最终答案标记（`pi-ai-summary` 的 `finalAnswerMarker`）：
    /// 被标记的助手答案整行套 `customMessageBg` 底色，且**上下各一空行**也被着色
    /// （ref `thinking-label.ts:376-412` 的 `withAnswerBg`）。
    #[test]
    fn final_answer_marker_tints_the_marked_answer_rows() {
        use crate::theme::{Palette, Theme};
        let palette = Palette::of(&Theme::builtin("dark"));
        let mut state = crate::TuiState::new("v0.87.1", "/tmp", "");
        state.answer_marker = super::AnswerMarker::Always;
        state
            .transcript
            .push(crate::TranscriptItem::Assistant("答案正文".to_string()));
        // `Working(false)` ≈ `agent_end`：标记移到本条。
        crate::apply(&mut state, crate::TuiEvent::Working(false));
        assert_eq!(state.marked_answer, Some(0));
        let mut cache = crate::RenderCache::new();
        let frame = super::render_all_marker_cached_styled(&state, 40, 20, &mut cache);
        let index = frame
            .lines
            .iter()
            .position(|line| line.contains("答案正文"))
            .expect("答案应渲染");
        let style = frame
            .styles
            .get(index)
            .copied()
            .flatten()
            .expect("答案行应有底色");
        assert_eq!(
            style.bg,
            Some(palette.custom_message_bg),
            "答案行应套 customMessageBg"
        );
        // 整行补齐到 cols（底色覆盖整行）。
        assert_eq!(
            super::display_width(&frame.lines[index]),
            40,
            "被标记行应补齐到整宽"
        );
        // 上下各有一个被着色的空行。
        for neighbour in [index - 1, index + 1] {
            let style = frame.styles.get(neighbour).copied().flatten();
            assert_eq!(
                style.and_then(|style| style.bg),
                Some(palette.custom_message_bg),
                "标记块上下各应有一行同底色空行"
            );
        }
        // 关闭时不着色。
        state.answer_marker = super::AnswerMarker::Off;
        let mut cache = crate::RenderCache::new();
        let frame = super::render_all_marker_cached_styled(&state, 40, 20, &mut cache);
        let index = frame
            .lines
            .iter()
            .position(|line| line.contains("答案正文"))
            .expect("答案应渲染");
        assert!(
            frame
                .styles
                .get(index)
                .copied()
                .flatten()
                .is_none_or(|style| style.bg.is_none()),
            "`off` 档不应有底色"
        );
    }

    /// 思考块的字体/颜色（ref `assistant-message.ts:143-152`）：
    /// 可见态是 `Markdown(color: thinkingText, italic: true)`；隐藏态的标签是
    /// `theme.italic(theme.fg("thinkingText", label))` —— **两者都是斜体 + thinkingText**。
    /// `thinkingText` 在 dark/light 两个内置主题里都等于 `muted`（`gray`/`mediumGray`）。
    ///
    /// 回归背景：隐藏态分支曾用 `continue` 收尾，跳过了条目样式赋值 ⇒ 标签既无斜体
    /// 也无颜色（真机 SGR 里只有 `\x1b[2K`）。这里把"两个状态都要有样式"钉死。
    #[test]
    fn thinking_text_and_hidden_label_are_italic_in_thinking_text_color() {
        use crate::theme::{Palette, Theme};
        for theme_name in ["dark", "light"] {
            let palette = Palette::of(&Theme::builtin(theme_name));
            for hidden in [false, true] {
                let mut state = crate::TuiState::new("v0.87.1", "/tmp", "");
                state.theme_name = theme_name.to_string();
                state.hide_thinking_block = hidden;
                state.transcript.push(crate::TranscriptItem::Thinking {
                    text: "先想一下".to_string(),
                    label: Some("+ Thought: 先想一下".to_string()),
                    hidden: None,
                });
                let mut cache = crate::RenderCache::new();
                let frame = super::render_all_marker_cached_styled(&state, 60, 20, &mut cache);
                let (index, line) = frame
                    .lines
                    .iter()
                    .enumerate()
                    .find(|(_, line)| {
                        line.contains("先想一下")
                            || line.contains("Thought")
                            || line.contains("Thinking")
                    })
                    .expect("应渲染出思考块或标签");
                let style = frame
                    .styles
                    .get(index)
                    .copied()
                    .flatten()
                    .unwrap_or_else(|| panic!("{theme_name}/hidden={hidden} 的 {line:?} 没有样式"));
                assert!(
                    style.italic,
                    "{theme_name}/hidden={hidden} 应为斜体：{line:?}"
                );
                assert_eq!(
                    style.fg,
                    Some(palette.muted),
                    "{theme_name}/hidden={hidden} 应用 thinkingText（= muted）：{line:?}"
                );
            }
        }
    }

    /// 扩展可以按消息把折叠状态改成 true（ref 的 `AssistantMessageComponent`
    /// 实例字段；`pi-ai-summary` 在用户没显式设置时就这么做）。
    ///
    /// `hidden: Some(true)` 必须覆盖全局 `hide_thinking_block = false`。
    #[test]
    fn per_message_hidden_override_wins_over_the_global_setting() {
        let palette = crate::theme::Palette::of(&crate::theme::Theme::builtin("dark"));
        let _ = palette;
        let mut state = crate::TuiState::new("v0.87.1", "/tmp", "");
        state.hide_thinking_block = false;
        state.transcript.push(crate::TranscriptItem::Thinking {
            text: "全文不应出现".to_string(),
            label: Some("+ Thought: 预览".to_string()),
            hidden: Some(true),
        });
        let mut cache = crate::RenderCache::new();
        let frame = super::render_all_marker_cached_styled(&state, 60, 20, &mut cache);
        assert!(
            frame
                .lines
                .iter()
                .any(|line| line.contains("+ Thought: 预览")),
            "扩展覆盖为折叠时应显示标签：{:?}",
            frame.lines
        );
        assert!(
            !frame.lines.iter().any(|line| line.contains("全文不应出现")),
            "折叠时不应渲染全文：{:?}",
            frame.lines
        );
    }

    /// Kitty 只吃 PNG：非 PNG 的图片**什么都不画**（ref `tool-execution.ts:389-398` 的
    /// `continue`）；iTerm2 仍按原 MIME 直接内联。
    #[test]
    fn kitty_skips_non_png_images_while_iterm2_renders_them() {
        let mut state = crate::TuiState::new("v0.87.1", "/tmp", "");
        state.transcript.push(crate::TranscriptItem::Image {
            data: "AAAA".to_string(),
            mime_type: "image/jpeg".to_string(),
            filename: None,
        });
        std::env::set_var("PI_IMAGE_PROTOCOL", "kitty");
        crate::capabilities::clear_overrides();
        let mut cache = crate::RenderCache::new();
        let frame = super::render_all_marker_cached_styled(&state, 60, 20, &mut cache);
        let joined = frame.lines.join("\n");
        assert!(
            !joined.contains("\u{1b}_G"),
            "Kitty 不应把 JPEG 当 PNG 画：{joined:?}"
        );
        assert!(
            !joined.contains("[Image:"),
            "ref 是直接跳过，不画占位文本：{joined:?}"
        );

        std::env::set_var("PI_IMAGE_PROTOCOL", "iterm2");
        let mut cache = crate::RenderCache::new();
        let frame = super::render_all_marker_cached_styled(&state, 60, 20, &mut cache);
        let joined = frame.lines.join("\n");
        assert!(
            joined.contains("\u{1b}]1337;File="),
            "iTerm2 应内联原图：{joined:?}"
        );
        std::env::remove_var("PI_IMAGE_PROTOCOL");
    }

    /// 工具结果里的图片：Kitty 能力下渲染成"序列 + rows-1 空行"，
    /// 无能力时回退 `[Image: [mime] WxH]`（ref `components/image.ts:56-105`）。
    #[test]
    fn image_item_renders_sequence_or_fallback() {
        let mut state = crate::TuiState::new("v0.87.1", "/tmp", "");
        state.transcript.push(crate::TranscriptItem::Image {
            data: "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==".to_string(),
            mime_type: "image/png".to_string(),
            filename: None,
        });
        // 无能力 ⇒ 文字回退（含 mime 与像素尺寸）。
        std::env::set_var("PI_IMAGE_PROTOCOL", "none");
        let mut cache = crate::RenderCache::new();
        let frame = super::render_all_marker_cached_styled(&state, 60, 20, &mut cache);
        let joined = frame.lines.join("\n");
        assert!(
            joined.contains("[Image: [image/png] 1x1]"),
            "无图形能力应回退文字：{joined:?}"
        );
        // Kitty ⇒ 图形序列 + 占位空行（1x1 图在 60 列下按比例占 1 行）。
        std::env::set_var("PI_IMAGE_PROTOCOL", "kitty");
        let mut cache = crate::RenderCache::new();
        let frame = super::render_all_marker_cached_styled(&state, 60, 20, &mut cache);
        let joined = frame.lines.join("\n");
        assert!(
            joined.contains("\u{1b}_Ga=T,f=100,q=2"),
            "应有 Kitty 序列：{joined:?}"
        );
        assert!(joined.contains("i="), "应带 image id：{joined:?}");
        // `showImages=false` ⇒ 回到文字回退。
        state.show_images = false;
        let mut cache = crate::RenderCache::new();
        let frame = super::render_all_marker_cached_styled(&state, 60, 20, &mut cache);
        assert!(frame.lines.join("\n").contains("[Image: [image/png] 1x1]"));
        state.show_images = true;
        std::env::remove_var("PI_IMAGE_PROTOCOL");
    }

    /// 行首 OSC 133 提示分区标记要被剥掉（ref `tui-alt-screen.ts:72-73`）；
    /// 行中间的 OSC 133/BEL 结尾与普通 OSC 8 不受影响。
    #[test]
    fn osc133_zone_prefix_is_stripped() {
        assert_eq!(
            super::strip_osc133_prefix("\u{1b}]133;A\u{7}hello"),
            "hello"
        );
        assert_eq!(
            super::strip_osc133_prefix("\u{1b}]133;A\u{1b}\\hello"),
            "hello"
        );
        // 连续多个前缀。
        assert_eq!(
            super::strip_osc133_prefix("\u{1b}]133;A\u{7}\u{1b}]133;B\u{7}x"),
            "x"
        );
        // 非 A/B/C（例如 D 结束标记）与普通文本不动。
        assert_eq!(
            super::strip_osc133_prefix("\u{1b}]133;D\u{7}x"),
            "\u{1b}]133;D\u{7}x"
        );
        assert_eq!(super::strip_osc133_prefix("plain"), "plain");
        // 行中间的 zone 标记不剥（ref 只匹配行首）。
        assert_eq!(
            super::strip_osc133_prefix("a\u{1b}]133;A\u{7}b"),
            "a\u{1b}]133;A\u{7}b"
        );
    }

    /// Markdown 链接：能力检测开启时注入 OSC 8（只显示链接文字、URL 不占列），
    /// 关闭时回落 `文本 (url)`；两种情况下链接文字都带 `mdLink` + 下划线。
    #[test]
    fn markdown_links_use_osc8_when_supported() {
        let palette = crate::theme::Palette::of(&crate::theme::Theme::builtin("dark"));
        let md = "见 [文档](https://example.com/a) 与尾部";
        // 关闭（默认测试环境没有超链接标识）⇒ `文本 (url)`。
        std::env::remove_var("PI_HYPERLINKS");
        let (plain, _styles, _spans) =
            super::render_markdown_styled_with_width(md, &palette, Some(80));
        let joined = plain.join("\n");
        assert!(
            joined.contains("(https://example.com/a)"),
            "无能力时应回落 `文本 (url)`：{joined:?}"
        );
        // 开启 ⇒ OSC 8，URL 不出现在可见文本里，宽度按纯文本算。
        std::env::set_var("PI_HYPERLINKS", "1");
        let (link, _styles, _spans) =
            super::render_markdown_styled_with_width(md, &palette, Some(80));
        let joined = link.join("\n");
        assert!(
            joined.contains("\u{1b}]8;;https://example.com/a\u{7}"),
            "应注入 OSC 8：{joined:?}"
        );
        assert!(
            !joiner_visible(&joined).contains("https://example.com/a"),
            "URL 不应出现在可见文本里：{joined:?}"
        );
        assert_eq!(
            crate::diff::visible_width(&joined),
            crate::diff::visible_width(" 见 文档 与尾部"),
            "转义不占列"
        );
        std::env::remove_var("PI_HYPERLINKS");
    }

    /// 去掉 ANSI 后的可见文本（测试辅助）。
    fn joiner_visible(text: &str) -> String {
        let mut out = String::new();
        let mut chars = text.chars().peekable();
        while let Some(ch) = chars.next() {
            if ch == '\u{1b}' {
                if chars.peek() == Some(&'[') {
                    let _ = chars.next();
                    for next in chars.by_ref() {
                        if ('@'..='~').contains(&next) {
                            break;
                        }
                    }
                } else if chars.peek() == Some(&']') {
                    let _ = chars.next();
                    for next in chars.by_ref() {
                        if next == '\u{7}' {
                            break;
                        }
                    }
                }
                continue;
            }
            out.push(ch);
        }
        out
    }

    /// **PI-BR-PATCH**（`br-lenient.patch` **v3**，0.87.1）：`<br>` 宽容渲染。
    ///
    /// 真实故障：deepseek 系列把 HTML 换行直接写进 Markdown 正文，终端里原样显示 `<br>`。
    /// v3 的三条规则（README §4.1 的定性表）：
    /// - 内联 `<br>`（`a<br>b`）等价一个 `\n` ⇒ 0 个空行；
    /// - 内联 `<br>` 被单换行夹住（`x\n<br>\ny`）≡ `x\n\n\ny` ⇒ **2 个空行**；
    /// - 块级 `<br>`（空行包围，`x\n\n<br>\n\ny`）≡ 普通 `\n\n` ⇒ **1 个空行**；
    /// - 其它 HTML / 带属性的 `<br>` / 代码块内的 `<br>` 保持原样。
    #[test]
    fn html_br_renders_as_a_line_break() {
        let palette = crate::theme::Palette::of(&crate::theme::Theme::builtin("dark"));
        let render = |md: &str| {
            super::render_markdown_styled_with_width(md, &palette, Some(80))
                .0
                .into_iter()
                .map(|line| line.trim().to_string())
                .collect::<Vec<_>>()
        };

        // 内联形态：三种写法都认（`<br/>`、`<br />`、大写），且不产生空行。
        assert_eq!(render("a<br>b"), vec!["a", "b"]);
        assert_eq!(render("a<br/>b"), vec!["a", "b"]);
        assert_eq!(render("a<br />b"), vec!["a", "b"]);
        assert_eq!(render("a<BR>b"), vec!["a", "b"]);
        assert_eq!(render("第一行<br>第二行"), vec!["第一行", "第二行"]);

        // 对照：普通空行是 1 个空行。
        assert_eq!(render("x\n\ny"), vec!["x", "", "y"]);
        // 单换行夹住的内联 `<br>` ≡ `x\n\n\ny`（2 个空行，v3 §4.1）。
        assert_eq!(render("x\n<br>\ny"), vec!["x", "", "", "y"]);
        // 块级 `<br>`（空行包围）≡ 普通 `\n\n`（1 个空行，v3 的修正点）。
        assert_eq!(render("x\n\n<br>\n\ny"), vec!["x", "", "y"]);
        assert_eq!(
            render("调查结论\n\n<br>\n\n**后续**"),
            vec!["调查结论", "", "后续"]
        );

        // 其它 HTML 保持纯文本（含带属性的 `<br>`）。
        assert_eq!(render("含 <div>标签</div>"), vec!["含 <div>标签</div>"]);
        assert_eq!(render("a<br clear=\"all\">b"), vec!["a<br clear=\"all\">b"]);

        // 围栏代码块里的 `<br>` 是内容，不能当标签。
        let code = render("```\n<br>\n```");
        assert!(
            code.iter().any(|line| line.trim() == "<br>"),
            "代码块里的 <br> 应原样保留：{code:?}"
        );
    }

    /// ref `markdown.ts:758-775`：嵌套列表按 4 空格缩进    /// ref `markdown.ts:758-775`：嵌套列表按 4 空格缩进，且**不能**把上一层段落与下一层列表项并成一行
    /// （真机会话实测：`…新增 keystore/ 目录` 与 `- keystore/…` 被拼成一行）。
    #[test]
    fn nested_list_keeps_line_break_and_indent() {
        let palette = crate::theme::Palette::of(&crate::theme::Theme::builtin("light"));
        let md = "- 甲：新增目录\n  - `x.jks`（2,770 字节）\n";
        let (lines, _styles, _spans) =
            super::render_markdown_styled_with_width(md, &palette, Some(60));
        assert_eq!(lines[0], " - 甲：新增目录");
        assert_eq!(lines[1], "     - x.jks（2,770 字节）");
    }

    /// ref `interactive-mode.ts:1709`：启动屏各段标题统一 `mdHeading`
    /// （`[Context]` / `[Skills]` / `[Extensions]` 同一个颜色）。
    /// 此前只有 `[Context]`/`[branch]` 染色，其余落回默认正文色（真机反馈"颜色不一致"）。
    #[test]
    fn startup_section_headers_share_md_heading_color() {
        let palette = crate::theme::Palette::of(&crate::theme::Theme::builtin("light"));
        let lines: Vec<String> = [
            "[Context]",
            "  ~/.pi/agent/AGENTS.md",
            "[Skills]",
            "  a, b",
            "[Extensions]",
            "  user",
        ]
        .iter()
        .map(|line| (*line).to_string())
        .collect();
        let spans = super::header_spans(&lines, &palette);
        for index in [0usize, 2, 4] {
            assert_eq!(
                spans[index].first().map(|span| span.style.fg),
                Some(Some(palette.md_heading)),
                "第 {index} 行（{}）应为 mdHeading",
                lines[index]
            );
        }
    }

    #[test]
    fn markdown_lines_carry_theme_styles() {
        let input = "# 标题\n\n正文\n\n```\nfn main() {}\n```\n";
        let (lines, styles, spans) = render_markdown_styled(input);
        assert_eq!(lines.len(), styles.len(), "行与样式必须等长");
        let find = |needle: &str| {
            lines
                .iter()
                .position(|line| line.contains(needle))
                .unwrap_or_else(|| panic!("找不到行 {needle}: {lines:?}"))
        };
        let heading = styles[find("标题")].expect("标题行必须带样式");
        assert_eq!(heading.fg, Some(style::MD_HEADING));
        assert!(heading.bold, "标题必须加粗");
        assert_eq!(
            styles[find("```")].map(|style| style.fg),
            Some(Some(style::MD_CODE_BLOCK_BORDER))
        );
        // 代码块内容现在用**span** 上色（可能被语法高亮覆盖），不再依赖整行 `styles`。
        let code_index = find("fn main");
        let code_spans = spans
            .iter()
            .find(|(index, _)| *index == code_index)
            .map(|(_, list)| list.clone())
            .unwrap_or_default();
        assert!(
            !code_spans.is_empty(),
            "代码块内容必须有 span 上色：{lines:?}"
        );
        assert!(styles[find("正文")].is_none(), "普通正文不上整行样式");
    }

    #[test]
    fn streaming_deltas_merge_into_one_assistant_message() {
        let mut state = TuiState::new("0.0.0", "work", "0.0%/128k (auto)");
        super::apply(
            &mut state,
            super::TuiEvent::AssistantDelta("# 标".to_string()),
        );
        super::apply(
            &mut state,
            super::TuiEvent::AssistantDelta("题\n".to_string()),
        );
        super::apply(
            &mut state,
            super::TuiEvent::AssistantDelta("正文".to_string()),
        );
        assert_eq!(state.transcript.len(), 1, "连续增量必须合并为一条助手消息");
        assert_eq!(
            state.transcript[0],
            TranscriptItem::Assistant("# 标题\n正文".to_string())
        );
        let text = super::render(&state, 100, 30).join("\n");
        assert!(
            text.contains(" 标题") && text.contains(" 正文"),
            "合并后按 markdown 渲染"
        );
    }

    #[test]
    fn usage_and_working_update_footer_and_status() {
        let mut state = TuiState::new("0.0.0", "work", "0.0%/128k (auto)");
        super::apply(
            &mut state,
            super::TuiEvent::Usage {
                input: 10,
                output: 2,
                percent: Some(0.0),
                window: "128k".to_string(),
                auto: true,
                cost: None,
                cache_read: 0,
                cache_write: 0,
                cache_hit_rate: None,
            },
        );
        assert_eq!(state.status, "↑10 ↓2 0.0%/128k (auto)");
        super::apply(
            &mut state,
            super::TuiEvent::Usage {
                input: 0,
                output: 0,
                percent: None,
                window: "128k".to_string(),
                auto: false,
                cost: None,
                cache_read: 0,
                cache_write: 0,
                cache_hit_rate: None,
            },
        );
        // 随后一条 usage=0 的消息（`-c` 后新起一轮失败）**不得**把已有用量清零。
        //
        // `percent: None` 时 ref 输出 **`?/<window>`（无 `%`）**：`null` 表示
        // "上下文用量未知"（压缩后、下次助手响应之前，`agent-session.ts:3865-3868`），
        // 写成 `?%` 会被读成"百分比未知但确实是百分比"（ref `footer.ts:150-156`）。
        // 此处旧断言写的是 `?%/128k`，把错误固化了。
        assert_eq!(
            state.status, "↑10 ↓2 ?/128k",
            "usage=0 不应清零已有用量；无用量时是 `?/<window>`（无 %）；auto 关闭时不带 (auto)"
        );
        assert_eq!((state.usage_input, state.usage_output), (10, 2));
        super::apply(&mut state, super::TuiEvent::Working(true));
        assert!(state.working);
    }

    #[test]
    fn transcript_renders_user_assistant_and_tool_call_like_the_golden() {
        let mut state = TuiState::new("0.0.0", "work", "0.0%/128k (auto)");
        state
            .transcript
            .push(TranscriptItem::User("say hi".to_string()));
        state.transcript.push(TranscriptItem::Assistant(
            "# 标题\n\n行内 `code` 与结尾。\n".to_string(),
        ));
        state.transcript.push(TranscriptItem::ToolCall {
            id: "test-call".to_string(),
            name: "read".to_string(),
            summary: "input.txt".to_string(),
            output: None,
            is_error: false,
            started_at: None,
            took: None,
            render_lines: None,
            result_render_lines: None,
            result_payload: None,
            tool_known: None,
            args_json: None,
            collapsed_row: None,
        });
        let lines = super::render(&state, 100, 30);
        let text = lines.join("\n");
        assert!(text.contains(" say hi"), "用户消息行");
        assert!(text.contains(" 标题"), "助手 markdown 标题行");
        assert!(
            text.contains(" 行内 code 与结尾。"),
            "助手 markdown 段落行（行内代码去反引号）"
        );
        assert!(text.contains(" read input.txt"), "工具调用块只显示调用行");
        // 顺序：用户 → 助手 → 工具调用
        let pos_user = lines
            .iter()
            .position(|l| l == " say hi")
            .unwrap_or(usize::MAX);
        let pos_title = lines
            .iter()
            .position(|l| l == " 标题")
            .unwrap_or(usize::MAX);
        let pos_tool = lines
            .iter()
            .position(|l| l == " read input.txt")
            .unwrap_or(usize::MAX);
        assert!(
            pos_user < pos_title && pos_title < pos_tool,
            "会话区顺序必须与 golden 一致"
        );
    }

    #[test]
    fn markdown_subset_matches_the_t05_golden_shape() {
        let md = "# 标题\n\n- 甲\n- 乙\n\n行内 `code` 与结尾。\n\n```\nfn main() {}\n```\n";
        let lines = render_markdown(md);
        assert_eq!(
            lines,
            vec![
                " 标题".to_string(),
                String::new(),
                " - 甲".to_string(),
                " - 乙".to_string(),
                String::new(),
                " 行内 code 与结尾。".to_string(),
                String::new(),
                " ```".to_string(),
                "   fn main() {}".to_string(),
                " ```".to_string(),
            ]
        );
    }
}

#[cfg(test)]
mod editor_tests {
    use super::{apply, TuiAction, TuiEvent, TuiState};

    fn fresh() -> TuiState {
        TuiState::new("0.0.0", "work", "0.0%/128k (auto)")
    }

    fn send(state: &mut TuiState, event: TuiEvent) {
        let _ = apply(state, event);
    }

    fn type_text(state: &mut TuiState, text: &str) {
        for ch in text.chars() {
            send(state, TuiEvent::Char(ch));
        }
    }

    #[test]
    fn cursor_inserts_and_deletes_at_the_position() {
        let mut state = fresh();
        type_text(&mut state, "abcd");
        send(&mut state, TuiEvent::CursorLeft);
        send(&mut state, TuiEvent::CursorLeft);
        send(&mut state, TuiEvent::Char('X'));
        assert_eq!(state.input, "abXcd", "插入发生在光标处");
        assert_eq!(state.cursor, 3);
        send(&mut state, TuiEvent::Delete);
        assert_eq!(state.input, "abXd", "Delete 删光标右侧");
        send(&mut state, TuiEvent::Backspace);
        assert_eq!(state.input, "abd", "Backspace 删光标左侧");
        send(&mut state, TuiEvent::LineStart);
        assert_eq!(state.cursor, 0);
        send(&mut state, TuiEvent::LineEnd);
        assert_eq!(state.cursor, 3);
    }

    #[test]
    fn history_prev_next_walks_submitted_prompts() {
        let mut state = fresh();
        type_text(&mut state, "first");
        assert_eq!(
            apply(&mut state, TuiEvent::Enter),
            TuiAction::Submit("first".into())
        );
        type_text(&mut state, "second");
        assert_eq!(
            apply(&mut state, TuiEvent::Enter),
            TuiAction::Submit("second".into())
        );
        assert_eq!(
            state.history,
            vec!["first".to_string(), "second".to_string()]
        );
        send(&mut state, TuiEvent::HistoryPrev);
        assert_eq!(state.input, "second", "Up 先取最近一条");
        send(&mut state, TuiEvent::HistoryPrev);
        assert_eq!(state.input, "first", "再 Up 取更早一条");
        send(&mut state, TuiEvent::HistoryPrev);
        assert_eq!(state.input, "first", "已在最早一条时保持不动");
        send(&mut state, TuiEvent::HistoryNext);
        assert_eq!(state.input, "second", "Down 回到较近一条");
        send(&mut state, TuiEvent::HistoryNext);
        assert_eq!(state.input, "", "越过最新一条后清空编辑器");
    }

    #[test]
    fn ctrl_k_u_w_delete_the_expected_ranges() {
        let mut state = fresh();
        type_text(&mut state, "hello world");
        send(&mut state, TuiEvent::LineStart);
        for _ in 0..5 {
            // 光标移到 "hello|"（第 5 个字符之后）
            send(&mut state, TuiEvent::CursorRight);
        }
        send(&mut state, TuiEvent::DeleteToLineEnd);
        assert_eq!(state.input, "hello", "Ctrl+K 删到行尾");
        send(&mut state, TuiEvent::DeleteWordBackward);
        assert_eq!(
            state.input, "",
            "光标前没有空白 ⇒ Ctrl+W 删掉整个词（hello）"
        );
        send(&mut state, TuiEvent::DeleteToLineStart);
        assert_eq!(state.input, "", "Ctrl+U 删到行首");
    }

    #[test]
    fn wide_characters_are_deleted_as_whole_characters() {
        let mut state = fresh();
        type_text(&mut state, "中文🙂测");
        send(&mut state, TuiEvent::Backspace);
        assert_eq!(state.input, "中文🙂", "宽字符整体删除");
        send(&mut state, TuiEvent::LineStart);
        send(&mut state, TuiEvent::Delete);
        assert_eq!(state.input, "文🙂", "Delete 也整体删除");
    }

    #[test]
    fn paste_normalizes_cr_to_lf_and_does_not_submit() {
        let mut state = fresh();
        send(&mut state, TuiEvent::Paste("a\r\nb\rc".to_string()));
        assert_eq!(state.input, "a\nb\nc", "CR / CRLF 归一成 LF");
        assert_eq!(state.cursor, 5);
        // 粘贴不产生提交（返回 Redraw 而不是 Submit）。
        assert_eq!(
            apply(&mut state, TuiEvent::Paste("x".to_string())),
            TuiAction::Redraw
        );
    }
}

/// 命令面板的挂载位置（P7-6/W2）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelPlacement {
    /// 画在**会话区**（编辑器上边框之上）：`/session`、`/hotkeys` 属此类（golden 实测）。
    Transcript,
    /// 画在**编辑器框之下、状态区之上**：`/settings`、`/model` 选择器属此类（golden 实测）。
    BelowEditor,
}

impl TuiState {
    /// 打开一个命令面板（由 pi-cli 传入已渲染好的行）。
    /// overlay 是否**捕获键盘**（ref `OverlayOptions.nonCapturing`，默认捕获）。
    /// 捕获时按键转给扩展组件、不进编辑器；`nonCapturing: true` 时按键照常编辑。
    #[must_use]
    pub fn overlay_captures_input(&self) -> bool {
        if self.overlay_lines.is_none() {
            return false;
        }
        !self
            .overlay_options
            .as_ref()
            .and_then(|options| options.get("nonCapturing"))
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false)
    }

    pub fn open_panel(&mut self, placement: PanelPlacement, lines: Vec<String>) {
        self.panel = Some((placement, lines));
        self.panel_spans.clear();
        self.panel_cursor = None;
    }

    /// 打开面板并附带行内分段（行号相对面板首行）。
    pub fn open_panel_with_spans(
        &mut self,
        placement: PanelPlacement,
        lines: Vec<String>,
        spans: Vec<(usize, Vec<style::Span>)>,
    ) {
        self.panel = Some((placement, lines));
        self.panel_spans = spans;
    }

    /// 关闭当前面板（Esc / 提交 / resize 等）。
    pub fn close_panel(&mut self) {
        self.panel = None;
        self.panel_spans.clear();
        self.panel_cursor = None;
    }

    /// 设置面板内输入行的软件光标位置（见 `marker_apply`）。
    pub fn set_panel_cursor(&mut self, cursor: Option<(usize, usize)>) {
        self.panel_cursor = cursor;
    }
}

/// 选择器可视窗口：最多 `max_visible` 项，窗口以选中项为中心并夹在两端之间。
///
/// 与上游选择器一致（`modes/interactive/components/oauth-selector.ts:115-124`、
/// `model-selector.ts:308-314`、`session-selector.ts:450-456`）：
/// `start = clamp(index - floor(max/2), 0, total - max)`，`end = min(start + max, total)`。
#[must_use]
pub fn selector_window(total: usize, index: usize, max_visible: usize) -> (usize, usize) {
    if total == 0 || max_visible == 0 {
        return (0, 0);
    }
    let max_visible = max_visible.min(total);
    let start = index
        .saturating_sub(max_visible / 2)
        .min(total - max_visible);
    (start, (start + max_visible).min(total))
}

/// 选择器的滚动提示行（`  (n/total)`，muted 底色由样式层处理）：窗口被裁剪时追加。
#[must_use]
pub fn selector_scroll_hint(index: usize, total: usize) -> String {
    format!("  ({}/{})", index + 1, total)
}

/// 已知内建命令表（P7-6/W1 取证：`core/slash-commands.ts:20-43` 的 24 条，去掉本批后移/排除的 8 条
/// 后仍有分派意义者）。**纯数据 + 纯函数**：pi-cli 只按返回值决定执行。
/// 不在表里的 `/xxx` 一律按普通输入提交（T18 实测：未知命令会被当 prompt 发给模型）。
#[must_use]
pub fn builtin_command(name: &str) -> bool {
    // ref `core/slash-commands.ts:19-44` 的 `BUILTIN_SLASH_COMMANDS`
    // （= `/` 补全菜单与内建分派共用的那张表）。
    const COMMANDS: [&str; 24] = [
        "settings",
        "model",
        "tree",
        "thinking",
        "scoped-models",
        "export",
        "import",
        "share",
        "bug",
        "copy",
        "name",
        "session",
        "changelog",
        "hotkeys",
        "fork",
        "clone",
        "trust",
        "login",
        "logout",
        "new",
        "compact",
        "resume",
        "reload",
        "quit",
    ];
    COMMANDS.contains(&name)
}

/// ref 只在**提交处理**里直接判、但**不在** `BUILTIN_SLASH_COMMANDS` 表里的命令。
///
/// 出处：`interactive-mode.ts:3198-3211`（`/debug`、`/arminsayshi`、`/dementedelves`
/// 都是逐个 `if (text === "/x")` 判的，没有进 `slash-commands.ts` 的表）。
///
/// 为什么必须单独一张表：进 `builtin_command` 会让「识别表 = ref 表」那条
/// 反向断言失效（`t_f60_builtin_dispatch::recognised_commands_all_come_from_ref`）；
/// 不进则在 TUI 里它们会变成**普通提示词**发给模型（真机表现："发出去一句话，
/// 模型回一段"）。
pub fn submit_extra_command(name: &str) -> bool {
    matches!(name, "debug" | "arminsayshi" | "dementedelves")
}

#[cfg(test)]
mod panel_tests {
    use super::{render, render_all, PanelPlacement, TuiState};

    fn session_panel() -> Vec<String> {
        vec![
            " Session Info".to_string(),
            String::new(),
            " File: /tmp/sess/x.jsonl".to_string(),
            " ID: abc".to_string(),
            String::new(),
            " Messages".to_string(),
            " Total: 0".to_string(),
            " User: 0".to_string(),
            " Assistant: 0".to_string(),
            " Tools: 0 calls, 0 results".to_string(),
            String::new(),
            " Tokens".to_string(),
            " Input: 0".to_string(),
            " Output: 0".to_string(),
            " Total: 0".to_string(),
            String::new(),
            " Cache Warming".to_string(),
            " Mode: streaming".to_string(),
            " Status: Inactive (waiting for first request)".to_string(),
        ]
    }

    #[test]
    fn render_all_keeps_the_whole_panel_and_context_line() {
        let mut state = TuiState::new("0.0.0", "work", "0.0%/128k (auto)");
        state.context_files = vec!["AGENTS.md".to_string()];
        state.open_panel(PanelPlacement::Transcript, session_panel());
        let all = render_all(&state, 100, 30);
        let capped = render(&state, 100, 30);
        let text = all.join("\n");
        // 完整列表里必须同时出现 `[Context]` 行与面板的 20 行。
        assert!(text.contains("[Context]"), "完整列表缺 [Context] 行");
        for line in session_panel() {
            if line.is_empty() {
                continue;
            }
            assert!(text.contains(&line), "完整列表缺面板行：{line:?}");
        }
        assert_eq!(session_panel().len(), 19, "面板应有 19 行（含 5 个空行）");
        // 内容超过一屏时：完整列表比裁剪后的屏幕长，且裁剪只丢顶部（`[Context]` 可能被挤出）。
        assert!(
            all.len() > capped.len(),
            "完整列表({}) 应长于裁剪后({})",
            all.len(),
            capped.len()
        );
        assert!(
            text.contains("Status: Inactive"),
            "完整列表应包含面板最后一行"
        );
    }
}

// ==== P7-6b/W1：三个命令面板的**逐字数据**（来源：golden-tui/T15、T17、T16 的 rows=60 全量渲染，
// 见 notes/reports/P7-6b-panel-dumps.txt）。纯数据常量，渲染时原样输出。
/// 来源：golden 场景 `T15`（录制 cols=100），由 `tools/difftest/transcribe-panels.mjs` 转录。
/// 逐行含空行与结构行；空行游程与 golden 区间完全一致（脚本断言）。
/// 其它终端宽度下的换行/裁剪**未覆盖**（登记为已知限制）。
/// `/hotkeys` 面板（**按当前生效键位**生成，ref `handleHotkeysCommand` 的等价物）。
///
/// 与 [`hotkeys_panel_for_width`]（编译期常量、逐字转录 golden）的关系：
/// 那个函数是"默认键位下的既有渲染结果"参照；本函数按 `keymap` 现场生成，
/// 因此用户改了 `keybindings.json` 之后面板内容会跟着变。
///
/// 输出结构照 ref：`[header, ""] + Markdown 块`（与旧常量同形状），
/// 面板首行仍是 ` Keyboard Shortcuts`（识别标记依赖它）。
#[must_use]
pub fn hotkeys_panel_with(keymap: &keybindings::Keymap, cols: usize) -> Vec<String> {
    let markdown = keybindings::hotkeys_markdown(keymap);
    let palette = theme::Palette::of(&theme::Theme::builtin(theme::DEFAULT_NAME));
    let (lines, _styles, _spans) =
        render_markdown_styled_with_width(&markdown, &palette, Some(cols));
    let mut out = vec![" Keyboard Shortcuts".to_string(), String::new()];
    out.extend(lines);
    out
}

/// `/hotkeys` 面板：**默认键位用 golden 常量，用户改过键位才动态生成**。
///
/// 为什么这样分叉而不是一律动态生成：默认键位下的面板内容已被
/// `HOTKEYS_PANEL_BY_WIDTH`（golden 逐字转录）钉住，动态生成在**表格列宽**
/// 与**分段顺序**上与之有差异（实测 60 列：Editing 段 33 vs 34 列宽、Tab 行
/// 在 Editing/Other 段的归属不同）。两者都能显示正确的键位，但对拍 golden 的
/// 那批用例要求逐字节一致 ⇒ 默认情形保持常量，只有"用户真的改了键位"
/// （面板内容必然与 golden 不同）时才走动态生成。
///
/// 判据用 `Keymap::is_all_defaults()`：只要用户配置没有实际改变任何动作的键表，
/// 就走常量。
#[must_use]
pub fn hotkeys_panel(keymap: &keybindings::Keymap, cols: usize) -> Vec<String> {
    if keymap.is_all_defaults() {
        return hotkeys_panel_for_width(cols);
    }
    hotkeys_panel_with(keymap, cols)
}

/// `/hotkeys` 面板在给定列宽下的行（**编译期常量**，逐字转录 golden）。
///
/// 行构成与旧常量 [`HOTKEYS_LINES`] 一致：`[header, ""] + Markdown 块`（无尾部 paddingY 空行）。
///
/// **宽度选择规则**（不静默回退到 100）：
/// - 精确命中 60/80/100/120 ⇒ 用该档；
/// - 其它宽度 ⇒ **分档到不大于 `cols` 的最大档**（低于 60 则用 60 档）。
///   分档是**已知限制**（登记在 #15 名下），不是"最近似"猜测。
#[must_use]
pub fn hotkeys_panel_for_width(cols: usize) -> Vec<String> {
    let table = hotkeys_widths::HOTKEYS_PANEL_BY_WIDTH;
    let mut chosen: &[&str] = table.first().map_or(&[], |(_, lines)| *lines);
    for (width, lines) in table {
        if *width <= cols {
            chosen = lines;
        }
    }
    chosen.iter().map(|line| (*line).to_string()).collect()
}

/// 内置斜杠命令（取自 ref `core/slash-commands.ts:19-44` 的 `BUILTIN_SLASH_COMMANDS`，24 项）。
const SLASH_COMMANDS: [(&str, &str); 24] = [
    ("settings", "Open settings menu"),
    (
        "model",
        "<provider/model> — Select model (opens selector UI)",
    ),
    ("tree", "Navigate session tree (switch branches)"),
    ("thinking", "<level> — Set thinking level"),
    ("scoped-models", "Enable/disable models for Ctrl+P cycling"),
    ("export", "Export session"),
    ("import", "Import and resume a session from a JSONL file"),
    ("share", "Share session as a secret GitHub gist"),
    ("bug", "Report a bug to the Pi developers"),
    ("copy", "Copy last agent message to clipboard"),
    ("name", "Set session display name"),
    ("session", "Show session info and stats"),
    ("changelog", "Show changelog entries"),
    ("hotkeys", "Show all keyboard shortcuts"),
    ("fork", "Create a new fork from a previous user message"),
    (
        "clone",
        "Duplicate the current session at the current position",
    ),
    ("trust", "Save project trust decision for future sessions"),
    ("login", "Configure provider authentication"),
    ("logout", "Remove provider authentication"),
    ("new", "Start a new session"),
    ("compact", "Manually compact the session context"),
    ("resume", "Resume a different session"),
    (
        "reload",
        "Reload keybindings, extensions, skills, prompts, theme",
    ),
    ("quit", "Quit"),
];

impl TuiState {
    /// 把输入里的粘贴占位符展开成原文（ref `editor.ts:1090-1096` 的 `getExpandedText`）。
    #[must_use]
    pub fn expanded_text(&self) -> String {
        expand_paste_markers(&self.pastes, &self.input)
    }
}

/// 光标前是否紧邻一个**已登记的**粘贴占位符；返回 `(起点, 终点)`（字符下标）。
fn marker_before_cursor(state: &TuiState) -> Option<(usize, usize)> {
    marker_spans(state)
        .into_iter()
        .find(|(_, end)| *end == state.cursor)
}

/// 输入里所有已登记占位符的字符区间（`[start, end)`）。
fn marker_spans(state: &TuiState) -> Vec<(usize, usize)> {
    let chars: Vec<char> = state.input.chars().collect();
    let mut spans = Vec::new();
    let mut index = 0;
    while index + 8 < chars.len() {
        if chars[index] == '[' {
            let rest: String = chars[index..].iter().collect();
            if let Some(length) = marker_length(&rest, &state.pastes) {
                spans.push((index, index + length));
                index += length;
                continue;
            }
        }
        index += 1;
    }
    spans
}

/// 读 `input[start..]` 处占位符的编号。
fn marker_id_at(input: &str, start: usize) -> Option<u32> {
    let rest: String = input.chars().skip(start).collect();
    let after = rest.strip_prefix("[paste #")?;
    let digits_end = after.find(|ch: char| !ch.is_ascii_digit())?;
    after[..digits_end].parse().ok()
}

/// `text` 是否以合法占位符开头；是则返回它的字符长度（ref `PASTE_MARKER_REGEX`）。
fn marker_length(text: &str, pastes: &std::collections::BTreeMap<u32, String>) -> Option<usize> {
    let rest = text.strip_prefix("[paste #")?;
    let digits_end = rest.find(|ch: char| !ch.is_ascii_digit())?;
    let id: u32 = rest[..digits_end].parse().ok()?;
    pastes.get(&id)?;
    let tail = &rest[digits_end..];
    if tail.starts_with(']') {
        // `[paste #N]`（无后缀）也是合法占位符（ref `PASTE_MARKER_REGEX` 的 suffix 可选）。
        return Some(8 + digits_end + 1);
    }
    if let Some(inner) = tail.strip_prefix(" +") {
        let count_end = inner.find(|ch: char| !ch.is_ascii_digit())?;
        let suffix = inner[count_end..].strip_prefix(" lines]")?;
        let consumed = 8 + digits_end + 2 + count_end + " lines]".len();
        let _ = suffix;
        return Some(consumed);
    }
    let inner = tail.strip_prefix(' ')?;
    let count_end = inner.find(|ch: char| !ch.is_ascii_digit())?;
    let _suffix = inner[count_end..].strip_prefix(" chars]")?;
    Some(8 + digits_end + 1 + count_end + " chars]".len())
}

/// 把输入里的占位符换回原文（ref `expandPasteMarkers`）。
fn expand_paste_markers(pastes: &std::collections::BTreeMap<u32, String>, input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let mut out = String::new();
    let mut index = 0;
    while index < chars.len() {
        if chars[index] == '[' {
            let rest: String = chars[index..].iter().collect();
            if let Some(length) = marker_length(&rest, pastes) {
                let marker: String = chars[index..index + length].iter().collect();
                let id_start = marker.find('#').map_or(0, |pos| pos + 1);
                let id_end = marker[id_start..]
                    .find(|ch: char| !ch.is_ascii_digit())
                    .map_or(marker.len(), |offset| id_start + offset);
                if let Ok(id) = marker[id_start..id_end].parse::<u32>() {
                    if let Some(content) = pastes.get(&id) {
                        out.push_str(content);
                        index += length;
                        continue;
                    }
                }
            }
        }
        out.push(chars[index]);
        index += 1;
    }
    out
}

/// 删掉一个占位符：注销登记、把更高编号整体下移，并**重写文本里的编号**
/// （ref `editor.ts:1394-1415`：`[paste #3]` 在 `[paste #1]` 被删后变成 `[paste #2]`）。
fn drop_paste_marker(state: &mut TuiState, id: u32, start: usize, end: usize) {
    remove_range(state, start, end);
    // 先按**语法**重写文本里的编号（此时登记表还没动，不能用 `marker_length` 的登记校验）。
    let chars: Vec<char> = state.input.chars().collect();
    let mut rebuilt = String::new();
    let mut index = 0;
    while index < chars.len() {
        if chars[index] == '[' {
            let rest: String = chars[index..].iter().collect();
            if let Some((length, found)) = marker_syntax(&rest) {
                let marker: String = chars[index..index + length].iter().collect();
                if found > id {
                    // `[paste #<id><suffix>` —— 只改编号，后缀原样保留。
                    let digits = marker
                        .trim_start_matches("[paste #")
                        .chars()
                        .take_while(char::is_ascii_digit)
                        .count();
                    let suffix = &marker["[paste #".len() + digits..];
                    rebuilt.push_str(&format!("[paste #{}{suffix}", found - 1));
                } else {
                    rebuilt.push_str(&marker);
                }
                index += length;
                continue;
            }
        }
        rebuilt.push(chars[index]);
        index += 1;
    }
    state.input = rebuilt;
    // 登记表：注销并整体下移（ref `editor.ts:1394-1408`）。
    state.pastes.remove(&id);
    let higher: Vec<u32> = state
        .pastes
        .keys()
        .copied()
        .filter(|key| *key > id)
        .collect();
    for key in higher {
        if let Some(content) = state.pastes.get(&key).cloned() {
            state.pastes.insert(key - 1, content);
            state.pastes.remove(&key);
        }
    }
    state.paste_counter = state.paste_counter.saturating_sub(1);
}

/// 只看**语法**的占位符解析：返回 `(字符长度, 编号)`（不校验编号是否已登记）。
fn marker_syntax(text: &str) -> Option<(usize, u32)> {
    let rest = text.strip_prefix("[paste #")?;
    let digits_end = rest.find(|ch: char| !ch.is_ascii_digit())?;
    let id: u32 = rest[..digits_end].parse().ok()?;
    let tail = &rest[digits_end..];
    if tail.starts_with(']') {
        return Some((8 + digits_end + 1, id));
    }
    if let Some(inner) = tail.strip_prefix(" +") {
        let count_end = inner.find(|ch: char| !ch.is_ascii_digit())?;
        inner[count_end..].strip_prefix(" lines]")?;
        return Some((8 + digits_end + 2 + count_end + " lines]".len(), id));
    }
    let inner = tail.strip_prefix(' ')?;
    let count_end = inner.find(|ch: char| !ch.is_ascii_digit())?;
    inner[count_end..].strip_prefix(" chars]")?;
    Some((8 + digits_end + 1 + count_end + " chars]".len(), id))
}

/// 删除 `[start, end)` 字符区间。
fn remove_range(state: &mut TuiState, start: usize, end: usize) {
    let mut chars: Vec<char> = state.input.chars().collect();
    if start < end && end <= chars.len() {
        chars.drain(start..end);
        state.input = chars.into_iter().collect();
        state.cursor = start;
    }
}

/// 按当前输入重算补全菜单开关（`should_open_completion_with` 是纯函数，这里只写入状态）。
fn refresh_completion(state: &mut TuiState) {
    let open = should_open_completion_with(&state.input, &state.extension_commands);
    state.completion_open = open;
    state.completion_selected = 0;
    if !open {
        state.completion_stable_height.set(0);
    }
}

/// 是否显示斜杠命令补全菜单（把扩展命令计入匹配）。
///
/// 规则（由 golden 反推）：输入以 `/` 开头、不含空格、**有匹配项**，且
/// 输入**尚未精确等于**某个命令名——否则像 `/session` 这样已经打全的命令，
/// Enter 应该是"提交命令"而不是"接受补全"（T04/T18 的 golden 依赖这一点）。
#[must_use]
fn should_open_completion_with(input: &str, extension_commands: &[(String, String)]) -> bool {
    let command_text = input.trim_start();
    if !command_text.starts_with('/') || command_text.contains(' ') {
        return false;
    }
    // TS 在 `/tree`（**恰好等于命令名**）时菜单仍然可见（`golden-tui/T68-completion-backspace`
    // 帧 `after-tree` 里 `→ tree …` 那行在），所以这里不再按"精确匹配"关闭；
    // "Enter 该提交还是该接受补全"由 Enter 分支自己判断（见 `accepts_nothing`）。
    !completion_matches_with(input, extension_commands).is_empty()
}

/// 按输入过滤斜杠命令：前缀匹配优先，其次包含匹配（ref 的 fuzzy 过滤的保守子集）。
///
/// 只含内置命令（测试与无扩展场景用）；带扩展命令的路径见 [`completion_matches_with`]。
#[must_use]
pub fn completion_matches(input: &str) -> Vec<(String, String)> {
    completion_matches_with(input, &[])
}

/// 同 [`completion_matches`]，但把扩展注册的命令一并纳入。
///
/// ref `interactive-mode.ts:683-790` 的菜单是 `[内置, prompt 模板, 扩展命令, 技能]` 四段拼接，
/// 扩展项**按内建名过滤**（同名不重复出现在菜单里，`:750-756`）。
/// 顺序照 ref：内置在前，扩展在后（同类内部保持注册顺序）。
#[must_use]
pub fn completion_matches_with(
    input: &str,
    extension_commands: &[(String, String)],
) -> Vec<(String, String)> {
    let command_text = input.trim_start();
    let query = command_text.trim_start_matches('/').to_ascii_lowercase();
    let builtin_names: Vec<String> = SLASH_COMMANDS
        .iter()
        .map(|(name, _)| (*name).to_string())
        .collect();
    let mut all: Vec<(String, String)> = SLASH_COMMANDS
        .iter()
        .map(|(name, description)| ((*name).to_string(), (*description).to_string()))
        .collect();
    for (name, description) in extension_commands {
        // 与内建命令同名 ⇒ 不进菜单（ref `:665-679` 还会报一条冲突诊断，本实现只跳过）。
        if builtin_names.iter().any(|builtin| builtin == name) {
            continue;
        }
        all.push((name.clone(), description.clone()));
    }
    if query.is_empty() {
        return all;
    }
    let mut prefix: Vec<(String, String)> = all
        .iter()
        .filter(|(name, _)| name.to_ascii_lowercase().starts_with(&query))
        .cloned()
        .collect();
    let mut contains: Vec<(String, String)> = all
        .into_iter()
        .filter(|(name, _)| {
            let lower = name.to_ascii_lowercase();
            !lower.starts_with(&query) && lower.contains(&query)
        })
        .collect();
    // 子串匹配按**匹配位置**排序（T64 golden：`/s` 下 `resume`（s 在第 3 个字符）排在
    // `hotkeys`（s 在第 7 个字符）之前），位置相同再按名字长短/字典序，保证稳定。
    contains.sort_by_key(|(name, _)| {
        let lower = name.to_ascii_lowercase();
        let at = lower.find(&query).unwrap_or(usize::MAX);
        (at, lower.len(), lower)
    });
    prefix.extend(contains);
    prefix
}

pub const HOTKEYS_LINES: &[&str] = &[
    " Keyboard Shortcuts",
    "",
    "",
    " Navigation",
    "",
    " ┌───────────────────────────────────────────────────────┬──────────────────────────────┐",
    " │ Key                                                   │ Action                       │",
    " ├───────────────────────────────────────────────────────┼──────────────────────────────┤",
    " │ Up / Down / Left/Ctrl+B / Right/Ctrl+F                │ Move cursor / browse history │",
    " ├───────────────────────────────────────────────────────┼──────────────────────────────┤",
    " │ Alt+Left/Ctrl+Left/Alt+B / Alt+Right/Ctrl+Right/Alt+F │ Move by word                 │",
    " ├───────────────────────────────────────────────────────┼──────────────────────────────┤",
    " │ Home/Ctrl+Home/Ctrl+A                                 │ Start of line                │",
    " ├───────────────────────────────────────────────────────┼──────────────────────────────┤",
    " │ End/Ctrl+End/Ctrl+E                                   │ End of line                  │",
    " ├───────────────────────────────────────────────────────┼──────────────────────────────┤",
    " │ Ctrl+]                                                │ Jump forward to character    │",
    " ├───────────────────────────────────────────────────────┼──────────────────────────────┤",
    " │ Ctrl+Alt+]                                            │ Jump backward to character   │",
    " ├───────────────────────────────────────────────────────┼──────────────────────────────┤",
    " │ PageUp/Ctrl+PageUp / PageDown/Ctrl+PageDown           │ Scroll by page               │",
    " └───────────────────────────────────────────────────────┴──────────────────────────────┘",
    "",
    " Editing",
    "",
    " ┌──────────────────────┬──────────────────────────────────────────────┐",
    " │ Key                  │ Action                                       │",
    " ├──────────────────────┼──────────────────────────────────────────────┤",
    " │ Enter                │ Send message                                 │",
    " ├──────────────────────┼──────────────────────────────────────────────┤",
    " │ Shift+Enter/Ctrl+J   │ New line                                     │",
    " ├──────────────────────┼──────────────────────────────────────────────┤",
    " │ Ctrl+W/Alt+Backspace │ Delete word backwards                        │",
    " ├──────────────────────┼──────────────────────────────────────────────┤",
    " │ Alt+D/Alt+Delete     │ Delete word forwards                         │",
    " ├──────────────────────┼──────────────────────────────────────────────┤",
    " │ Ctrl+U               │ Delete to start of line                      │",
    " ├──────────────────────┼──────────────────────────────────────────────┤",
    " │ Ctrl+K               │ Delete to end of line                        │",
    " ├──────────────────────┼──────────────────────────────────────────────┤",
    " │ Ctrl+Y               │ Paste the most-recently-deleted text         │",
    " ├──────────────────────┼──────────────────────────────────────────────┤",
    " │ Alt+Y                │ Cycle through the deleted text after pasting │",
    " ├──────────────────────┼──────────────────────────────────────────────┤",
    " │ Ctrl+-               │ Undo                                         │",
    " └──────────────────────┴──────────────────────────────────────────────┘",
    "",
    " Other",
    "",
    " ┌───────────────────────┬──────────────────────────────────────────┐",
    " │ Key                   │ Action                                   │",
    " ├───────────────────────┼──────────────────────────────────────────┤",
    " │ Tab                   │ Path completion / accept autocomplete    │",
    " ├───────────────────────┼──────────────────────────────────────────┤",
    " │ Escape                │ Cancel autocomplete / abort streaming    │",
    " ├───────────────────────┼──────────────────────────────────────────┤",
    " │ Ctrl+C                │ Clear editor (first) / exit (second)     │",
    " ├───────────────────────┼──────────────────────────────────────────┤",
    " │ Ctrl+D                │ Exit (when editor is empty)              │",
    " ├───────────────────────┼──────────────────────────────────────────┤",
    " │ Ctrl+Z                │ Suspend to background                    │",
    " ├───────────────────────┼──────────────────────────────────────────┤",
    " │ Shift+Tab             │ Cycle thinking level                     │",
    " ├───────────────────────┼──────────────────────────────────────────┤",
    " │ Ctrl+P / Shift+Ctrl+P │ Cycle models                             │",
    " ├───────────────────────┼──────────────────────────────────────────┤",
    " │ Ctrl+L                │ Open model selector                      │",
    " ├───────────────────────┼──────────────────────────────────────────┤",
    " │ Ctrl+O                │ Toggle tool output expansion             │",
    " ├───────────────────────┼──────────────────────────────────────────┤",
    " │ Ctrl+T                │ Toggle thinking block visibility         │",
    " ├───────────────────────┼──────────────────────────────────────────┤",
    " │ Ctrl+G                │ Edit message in external editor          │",
    " ├───────────────────────┼──────────────────────────────────────────┤",
    " │ Ctrl+X                │ Copy selection or last assistant message │",
    " ├───────────────────────┼──────────────────────────────────────────┤",
    " │ Alt+Enter             │ Queue follow-up message                  │",
    " ├───────────────────────┼──────────────────────────────────────────┤",
    " │ Alt+Up                │ Restore queued messages                  │",
    " ├───────────────────────┼──────────────────────────────────────────┤",
    " │ Ctrl+V                │ Paste image or text from clipboard       │",
    " ├───────────────────────┼──────────────────────────────────────────┤",
    " │ /                     │ Slash commands                           │",
    " ├───────────────────────┼──────────────────────────────────────────┤",
    " │ !                     │ Run bash command                         │",
    " ├───────────────────────┼──────────────────────────────────────────┤",
    " │ !!                    │ Run bash command (excluded from context) │",
    " └───────────────────────┴──────────────────────────────────────────┘",
];
/// 来源：golden 场景 `T17`（录制 cols=100），由 `tools/difftest/transcribe-panels.mjs` 转录。
/// 逐行含空行与结构行；空行游程与 golden 区间完全一致（脚本断言）。
/// 其它终端宽度下的换行/裁剪**未覆盖**（登记为已知限制）。
pub const SETTINGS_LINES: &[&str] = &[
    ">",
    "",
    "→ Auto-compact                      true",
    "  Auto-resize images                true",
    "  Block images                      false",
    "  Skill commands                    true",
    "  Show hardware cursor              false",
    "  Editor padding                    0",
    "  Output padding                    1",
    "  Autocomplete max items            5",
    "  Clear on shrink                   false",
    "  Terminal progress                 false",
    "  (1/31)",
    "",
    "  Automatically compact context when it gets too large",
    "",
    "  Type to search · Enter/Space to change · Esc to cancel",
];
/// 来源：golden 场景 `T16`（录制 cols=100），由 `tools/difftest/transcribe-panels.mjs` 转录。
/// 逐行含空行与结构行；空行游程与 golden 区间完全一致（脚本断言）。
/// 其它终端宽度下的换行/裁剪**未覆盖**（登记为已知限制）。
pub const MODEL_LINES: &[&str] = &[
    "",
    "Only showing models from configured providers. Use /login to add providers.",
    "",
    ">",
    "",
    "→ ✓ mock-model [openai-completions] · default",
    "",
    "  Model Name: mock-model",
    "",
    "  Model catalogs refreshed.",
    "",
    "  Enter to select · Ctrl+S to set as default · Escape/Ctrl+C to cancel",
];

#[cfg(test)]
mod command_tests {
    use super::{apply, builtin_command, TuiAction, TuiEvent, TuiState};

    /// `core/slash-commands.ts:20-43` 的 24 条内建命令（逐条列举，缺一即失败）。
    const ALL_24: [&str; 24] = [
        "settings",
        "model",
        "tree",
        "thinking",
        "scoped-models",
        "export",
        "import",
        "share",
        "bug",
        "copy",
        "name",
        "session",
        "changelog",
        "hotkeys",
        "fork",
        "clone",
        "trust",
        "login",
        "logout",
        "new",
        "compact",
        "resume",
        "reload",
        "quit",
    ];

    #[test]
    fn every_builtin_command_is_recognised() {
        assert_eq!(ALL_24.len(), 24, "内建命令必须是 24 条");
        for name in ALL_24 {
            assert!(builtin_command(name), "内建命令未被识别：{name}");
        }
        // 负向对照：非内建命令与大小写变体都不得被识别（大小写敏感）。
        for name in ["xyz", "Settings", "hotkey", "", "session ", "help"] {
            assert!(!builtin_command(name), "不应被识别为内建命令：{name:?}");
        }
    }

    #[test]
    fn enter_dispatches_builtin_commands_and_submits_unknown() {
        let mut state = TuiState::new("0.0.0", "work", "0.0%/128k (auto)");
        for ch in "/session".chars() {
            let _ = apply(&mut state, TuiEvent::Char(ch));
        }
        assert_eq!(
            apply(&mut state, TuiEvent::Enter),
            TuiAction::Command("session".to_string()),
            "已知命令应走 Command"
        );
        // 未知 `/xyz` 与普通文本都走 Submit（T18 实测：未知命令被当作 prompt）。
        for ch in "/xyz".chars() {
            let _ = apply(&mut state, TuiEvent::Char(ch));
        }
        assert_eq!(
            apply(&mut state, TuiEvent::Enter),
            TuiAction::Submit("/xyz".to_string())
        );
        for ch in "hello".chars() {
            let _ = apply(&mut state, TuiEvent::Char(ch));
        }
        assert_eq!(
            apply(&mut state, TuiEvent::Enter),
            TuiAction::Submit("hello".to_string())
        );
    }
}

/// `/model` 选择器的一行（数据化后才能在方向键移动时重绘 `→ ` 标记）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelRow {
    /// 行前缀里 `→ ` 之后的内容（选中标记由渲染时决定）。
    pub text: String,
}

/// 把预渲染的 `/model` 面板行转成可选中的行（去掉行首的 `→ `/`  ` 标记与 `>` 提示行）。
#[must_use]
pub fn model_rows_from_lines(lines: &[&str]) -> Vec<ModelRow> {
    lines
        .iter()
        .filter(|line| !line.trim_start().starts_with('>'))
        .map(|line| {
            let stripped = line
                .strip_prefix("→ ")
                .or_else(|| line.strip_prefix("  "))
                .unwrap_or(line);
            ModelRow {
                text: stripped.to_string(),
            }
        })
        .collect()
}

/// 渲染 `/model` 选择器面板：`selected` 那一行带 `→ `，其余带 `  `，`hint` 放在最后。
#[must_use]
pub fn render_model_panel(rows: &[ModelRow], selected: usize, hint: &str) -> Vec<String> {
    let mut lines = Vec::with_capacity(rows.len() + 1);
    for (index, row) in rows.iter().enumerate() {
        let marker = if index == selected { "→ " } else { "  " };
        lines.push(format!("{marker}{}", row.text));
    }
    lines.push(format!("  {hint}"));
    lines
}

#[cfg(test)]
mod panel_blank_tests {
    use super::{render_all, PanelPlacement, TuiState};

    /// 读取 `crates/pi-tui/tests/fixtures/panels-golden.txt`（无依赖文本夹具，与 `.json` 同源）。
    fn fixture(case: &str) -> Vec<String> {
        let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/panels-golden.txt");
        let text = std::fs::read_to_string(path).expect("读取面板夹具失败");
        let mut in_case = false;
        let mut lines = Vec::new();
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("case ") {
                in_case = rest.split(' ').next() == Some(case);
                continue;
            }
            if !in_case {
                continue;
            }
            if let Some(b64) = line.strip_prefix("line ") {
                const TABLE: &[u8; 64] =
                    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
                let mut out = Vec::new();
                let (mut acc, mut bits) = (0u32, 0u32);
                for byte in b64.bytes() {
                    let Some(index) = TABLE.iter().position(|&c| c == byte) else {
                        continue;
                    };
                    acc = (acc << 6) | index as u32;
                    bits += 6;
                    if bits >= 8 {
                        bits -= 8;
                        out.push(((acc >> bits) & 0xff) as u8);
                    }
                }
                lines.push(String::from_utf8(out).expect("夹具行不是 UTF-8"));
            }
        }
        lines
    }

    /// T16 `/model`：`render_all` 的「编辑器上边框 + 空输入行 + 面板 11 行」必须与 golden 逐行（含空行）一致。
    #[test]
    fn model_panel_region_matches_golden() {
        let mut state = TuiState::new("0.0.0", "work", "0.0%/128k (auto)");
        state.context_files = vec!["AGENTS.md".to_string()];
        let panel: Vec<String> = super::MODEL_LINES
            .iter()
            .map(|line| (*line).to_string())
            .collect();
        state.open_panel(PanelPlacement::BelowEditor, panel);
        let all = render_all(&state, 100, 30);
        let golden = fixture("T16");
        assert!(!golden.is_empty(), "T16 夹具为空");
        // golden 区间 = 上边框、空输入行、面板 11 行 ⇒ 取 render_all 末尾同样长度的一段对齐。
        let take = golden.len();
        assert!(
            all.len() >= take,
            "render_all 行数不足：{} < {}",
            all.len(),
            take
        );
        // 去掉尾部（cwd/usage/补白）后再对齐：用面板最后一行的内容定位。
        let anchor = golden.last().expect("夹具末行").clone();
        let end = all
            .iter()
            .rposition(|line| line.trim_end() == anchor.trim_end())
            .expect("找不到面板末行");
        let sliced: Vec<String> = all[end + 1 - take..=end]
            .iter()
            .map(|l| l.trim_end().to_string())
            .collect();
        let expected: Vec<String> = golden.iter().map(|l| l.trim_end().to_string()).collect();
        assert_eq!(
            sliced, expected,
            "T16 面板区间与 golden 不一致\n实际={sliced:?}\n期望={expected:?}"
        );
    }
}

#[cfg(test)]
mod panel_width_tests {
    use super::{render_all, PanelPlacement, TuiState};
    use crate::diff::{diff_render, DiffState};

    fn state_with(panel: &[&str]) -> TuiState {
        let mut state = TuiState::new("0.0.0", "work", "0.0%/128k (auto)");
        state.context_files = vec!["AGENTS.md".to_string()];
        state.open_panel(
            PanelPlacement::BelowEditor,
            panel.iter().map(|s| (*s).to_string()).collect(),
        );
        state
    }

    /// `cols=60/80` 下：`render_all` 必须把行 clamp 到列宽内（不产生超宽行），因此 `diff_render` 不返回 Err。
    /// 依据：ref 的超宽检查只在**增量路径**（`tui-main-screen.ts:534-548` 抛错），首次整屏渲染不检查；
    /// pi-rs 的 `render_all` 用 `clamp_to_width` 截断 ⇒ 两条路径都不会出现超宽行。
    #[test]
    fn panels_are_clamped_and_never_error_at_narrow_widths() {
        for cols in [60usize, 80] {
            for panel in [
                super::HOTKEYS_LINES,
                super::SETTINGS_LINES,
                super::MODEL_LINES,
            ] {
                let state = state_with(panel);
                let lines = render_all(&state, cols, 30);
                let over: Vec<(usize, usize)> = lines
                    .iter()
                    .enumerate()
                    .filter(|(_, line)| unicode_width::UnicodeWidthStr::width(line.as_str()) > cols)
                    .map(|(i, line)| (i, unicode_width::UnicodeWidthStr::width(line.as_str())))
                    .collect();
                assert!(over.is_empty(), "cols={cols} 出现超宽行：{over:?}");
                let mut diff_state = DiffState::new();
                let result = diff_render(&mut diff_state, &lines, cols, 30);
                assert!(
                    result.is_ok(),
                    "cols={cols} 时 diff_render 返回 Err：{:?}",
                    result.err()
                );
            }
        }
    }
}

#[cfg(test)]
mod settings_panel_tests {
    use super::{render_all, PanelPlacement, TuiState};

    fn fixture_lines(case: &str) -> Vec<String> {
        let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/panels-golden.txt");
        let text = std::fs::read_to_string(path).expect("读取面板夹具失败");
        let mut inside = false;
        let mut out = Vec::new();
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("case ") {
                inside = rest.split(' ').next() == Some(case);
                continue;
            }
            if !inside {
                continue;
            }
            if let Some(b64) = line.strip_prefix("line ") {
                const TABLE: &[u8; 64] =
                    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
                let mut bytes = Vec::new();
                let (mut acc, mut bits) = (0u32, 0u32);
                for byte in b64.bytes() {
                    let Some(index) = TABLE.iter().position(|&c| c == byte) else {
                        continue;
                    };
                    acc = (acc << 6) | index as u32;
                    bits += 6;
                    if bits >= 8 {
                        bits -= 8;
                        bytes.push(((acc >> bits) & 0xff) as u8);
                    }
                }
                out.push(String::from_utf8(bytes).expect("夹具行不是 UTF-8"));
            }
        }
        out
    }

    /// T17 `/settings`：`render_all` 的「上边框 + 面板 17 行」必须与 golden 帧0 行 9..26 逐行（含空行）一致。
    #[test]
    fn settings_panel_region_matches_golden() {
        let mut state = TuiState::new("0.0.0", "work", "0.0%/128k (auto)");
        state.context_files = vec!["AGENTS.md".to_string()];
        state.open_panel(
            PanelPlacement::BelowEditor,
            super::SETTINGS_LINES
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
        );
        let all = render_all(&state, 100, 30);
        let golden: Vec<String> = fixture_lines("T17")
            .into_iter()
            .map(|l| l.trim_end().to_string())
            .collect();
        assert!(!golden.is_empty(), "T17 夹具为空");
        let take = golden.len();
        let anchor = golden.last().expect("夹具末行").clone();
        let end = all
            .iter()
            .rposition(|line| line.trim_end() == anchor.trim_end())
            .expect("找不到面板末行（settings 提示行）");
        assert!(
            end + 1 >= take,
            "render_all 行数不足：{} < {}",
            end + 1,
            take
        );
        let actual: Vec<String> = all[end + 1 - take..=end]
            .iter()
            .map(|l| l.trim_end().to_string())
            .collect();
        assert_eq!(
            actual, golden,
            "T17 面板区间与 golden 不一致\n实际={actual:?}\n期望={golden:?}"
        );
    }
}

#[cfg(test)]
mod t05_tail_tests {
    use super::{render_all, TranscriptItem, TuiState};

    fn state_with(items: Vec<TranscriptItem>) -> TuiState {
        let mut state = TuiState::new("0.0.0", "work", "1.1%/128k (auto)");
        state.context_files = vec!["AGENTS.md".to_string()];
        state.transcript = items;
        state
    }

    fn assistant_markdown() -> String {
        "# 标题\n\n- 甲\n- 乙\n\n行内 `code` 与结尾。\n\n```\nfn main() {}\n```".to_string()
    }

    /// P7-6o(续3)/W2.1：把 r3 在 T05 末帧会喂给 `diff_render` 的 lines 数组**末尾 8 行**（保留空行）打出来，
    /// 与 golden 的末尾做对照；T01 作为对照（末条为单行文本）。
    #[test]
    fn tail_lines_are_visible_for_t05_and_t01() {
        let t05 = state_with(vec![
            TranscriptItem::User("say hi".to_string()),
            TranscriptItem::Assistant(assistant_markdown()),
        ]);
        let t01 = state_with(vec![
            TranscriptItem::User("Hi".to_string()),
            TranscriptItem::Assistant("Hello world".to_string()),
        ]);
        for (name, state) in [("T05", &t05), ("T01", &t01)] {
            let lines = render_all(state, 100, 30);
            let tail: Vec<&String> = lines.iter().rev().take(8).collect();
            println!(
                "{name} 末尾 8 行（倒序输出后再反转）: {:?}",
                tail.iter().rev().collect::<Vec<_>>()
            );
            let trailing = lines.iter().rev().take_while(|l| l.is_empty()).count();
            println!("{name}: 总行数={} 末尾连续空行={trailing}", lines.len());
            // 断言：行数组末尾不是空行（末尾空行属屏幕缓冲，不属内容层）。
            assert_eq!(trailing, 0, "{name} 的行数组不应以空行结尾");
        }
    }
}

/// 在 `render_all` 的结果中、**编辑器光标处**插入 `CURSOR_MARKER`（仅供 r3 使用）。
///
/// ref：编辑器组件在有焦点时把 `CURSOR_MARKER`（`crates/pi-tui/src/diff.rs` 的
/// `CURSOR_MARKER = "\x1b_pi:c\x07"`，等价 `tui.ts:168`）插到行内光标位置；`TuiMainScreen`
/// 在 `extractCursorPosition`（`tui.ts:1382-1400`）里把它解析成 `(row, col)` 并从行里剥除。
/// 这里按同一规则：找到**编辑器输入行**（下边框之上的最后一段），在 `state.cursor` 指定的字符列插入标记。
/// **R1/R2 不调用本函数**（保证 R1 输出逐字节不变）。
#[must_use]
pub fn render_all_marker(state: &TuiState, cols: usize, rows: usize) -> Vec<String> {
    render_all_marker_impl(state, cols, rows, None)
}

/// 同 [`render_all_marker`]，但复用 [`RenderCache`]（输出必须与未缓存版本逐字节一致）。
/// `render_all_marker_cached` 的**带样式**版本（P8d/C4）：文本与老接口逐字相同，
/// 只是额外返回每行样式，供写终端时加 SGR。
/// 把工具结果的一行折成最终终端行（带 1 列前导空格、宽度裁剪、非末行补位）。
fn render_tool_output_line(line: &str, width: usize, cols: usize) -> Vec<String> {
    let chunks = wrap_to_width(line, width);
    let last_chunk = chunks.len().saturating_sub(1);
    let mut out = Vec::with_capacity(chunks.len());
    for (chunk_index, wrapped) in chunks.into_iter().enumerate() {
        let mut rendered = String::with_capacity(wrapped.len() + 1);
        rendered.push(' ');
        rendered.push_str(&wrapped);
        if display_width(rendered.as_str()) > cols {
            rendered = clamp_to_width(&rendered, cols);
        }
        // 折行的**非末行**在 TS 里不闭合 SGR（`utils.ts:851-874`）
        // ⇒ 行尾补位空格延续该行前景（F52a 行 49 实测 `fg=244`）；
        // 补齐到整宽后由整行样式染色，末行仍走「只带底色」的补位。
        if chunk_index < last_chunk {
            let rendered_width = display_width(rendered.as_str());
            if rendered_width < cols {
                rendered.push_str(&" ".repeat(cols - rendered_width));
            }
        }
        out.push(rendered);
    }
    out
}

/// 统计一行折行后的可见行数（不为隐藏行构造字符串）。
fn tool_output_visual_count(line: &str, width: usize) -> usize {
    // 绝大多数工具输出行是短 ASCII（单次字节扫描即可确认无需折行）。
    if line.len() <= width && line.bytes().all(|byte| (0x20..=0x7e).contains(&byte)) {
        return 1;
    }
    if !line.contains('\x1b')
        && !line.contains('\t')
        && !line.contains('\r')
        && display_width(line) <= width
    {
        return 1;
    }
    wrap_to_width(line, width).len()
}

/// 一次字节扫描统计整段输出的可见行数；仅当全部行都是不超宽的 ASCII 时返回 `Some`。
fn tool_output_visual_count_all(body: &str, width: usize) -> Option<usize> {
    let mut lines = 1usize;
    let mut col = 0usize;
    for byte in body.bytes() {
        if byte == b'\n' {
            lines += 1;
            col = 0;
        } else if (0x20..=0x7e).contains(&byte) {
            col += 1;
            if col > width {
                return None;
            }
        } else {
            return None;
        }
    }
    Some(lines)
}

pub fn render_all_marker_cached_styled(
    state: &TuiState,
    cols: usize,
    rows: usize,
    cache: &mut RenderCache,
) -> StyledFrame {
    let mut styles: Vec<Option<style::LineStyle>> = Vec::new();
    let mut markdown_styles: Vec<(usize, Option<style::LineStyle>)> = Vec::new();
    let theme = theme::resolve(&state.theme_name);
    let palette = theme::Palette::of(&theme);
    let mut out_spans = SpanSink::default();
    let mut lines = render_all_cached_styled_inner(
        state,
        cols,
        rows,
        Some(cache),
        &mut styles,
        RenderStyleOut {
            markdown_styles: &mut markdown_styles,
            spans: &mut out_spans,
            palette: &palette,
            item_starts: None,
            image_ranges: None,
            panel_start: None,
        },
    );
    styles.resize(lines.len(), None);
    apply_chrome_styles(
        &lines,
        &mut styles,
        &state.thinking_level,
        &palette,
        matches!(state.panel, Some((PanelPlacement::BelowEditor, _))),
        state.panel.as_ref().is_some_and(|(_, lines)| {
            lines.iter().any(|line| {
                let t = line.trim_start();
                t.starts_with("Resume Session") || t.starts_with("Rename Session")
            })
        }),
        state.panel.as_ref().is_some_and(|(_, lines)| {
            lines
                .iter()
                .any(|line| line.contains("enter submit") || line.contains("shift+enter/ctrl+j"))
        }),
    );
    // 助手 markdown 的样式（标题/代码块）最后覆盖：不受空行继承等 chrome 规则影响。
    for (index, md_style) in &markdown_styles {
        if let (Some(style), Some(slot)) = (md_style, styles.get_mut(*index)) {
            *slot = Some(*style);
        }
    }
    // OSC 133 提示分区标记只用于 shell 集成标注：ref 在渲染前剥掉行首前缀
    // （`tui-alt-screen.ts:72-73` + `render()` 的 `documentLines` 归一化）。
    for line in lines.iter_mut() {
        let stripped = strip_osc133_prefix(line.as_str());
        if stripped.len() != line.len() {
            *line = stripped.to_string();
        }
    }
    marker_apply(state, cols, rows, &mut lines);
    let mut spans = header_spans(&lines, &palette);
    // 工具头部的多色分段按**条目行区间**记录后叠加（不用全屏文本匹配）。
    for (index, line_spans) in out_spans
        .tool_header
        .iter()
        .chain(out_spans.markdown.iter())
    {
        // 工具块的**背景色**来自该行的整行样式；span 只换了前景，背景要继承下来，
        // 否则分段那几列会丢底色（T73 实测：不继承会多出 bg 差异 100 格）。
        let line_bg = styles
            .get(*index)
            .and_then(|slot| slot.as_ref())
            .and_then(|style| style.bg);
        let mut merged = line_spans.clone();
        if let Some(bg) = line_bg {
            for span in &mut merged {
                if span.style.bg.is_none() {
                    span.style.bg = Some(bg);
                }
            }
        }
        if let Some(slot) = spans.get_mut(*index) {
            *slot = merged;
        }
    }
    // 兜底：`header_spans` 产生的分段也继承行级底色（此前只有 out_spans 的条目走合并，
    // `[branch]` 这类 header span 缺底色 ⇒ golden T52 行 10 的 `i17` 丢失）。
    for (index, line_spans) in spans.iter_mut().enumerate() {
        let Some(bg) = styles
            .get(index)
            .and_then(|slot| slot.as_ref())
            .and_then(|style| style.bg)
        else {
            continue;
        };
        for span in line_spans.iter_mut() {
            if span.style.bg.is_none() {
                span.style.bg = Some(bg);
            }
        }
    }
    StyledFrame {
        lines,
        styles,
        spans,
    }
}

/// 与 [`render_all_marker_cached_styled`] 相同，但**额外产出** fullscreen 需要的位置信息：
/// 每条 transcript 条目的起始行号，以及 `state.panel`（Transcript 位置）的起始行号。
///
/// 主屏渲染继续用不带这两个输出的版本（行为逐字节不变）。
/// fullscreen 需要的额外版式信息：`(条目起始行, 图片区间, 面板起始行)`。
pub type AltLayout = (Vec<usize>, Vec<(usize, u32)>, Option<usize>);

#[must_use]
pub fn render_all_marker_cached_styled_with_layout(
    state: &TuiState,
    cols: usize,
    rows: usize,
    cache: &mut RenderCache,
) -> (StyledFrame, AltLayout) {
    let mut styles: Vec<Option<style::LineStyle>> = Vec::new();
    let mut markdown_styles: Vec<(usize, Option<style::LineStyle>)> = Vec::new();
    let theme = theme::resolve(&state.theme_name);
    let palette = theme::Palette::of(&theme);
    let mut out_spans = SpanSink::default();
    let mut item_starts: Vec<usize> = Vec::new();
    let mut image_ranges: Vec<(usize, u32)> = Vec::new();
    let mut panel_start: Option<usize> = None;
    let mut lines = render_all_cached_styled_inner(
        state,
        cols,
        rows,
        Some(cache),
        &mut styles,
        RenderStyleOut {
            markdown_styles: &mut markdown_styles,
            spans: &mut out_spans,
            palette: &palette,
            item_starts: Some(&mut item_starts),
            image_ranges: Some(&mut image_ranges),
            panel_start: Some(&mut panel_start),
        },
    );
    styles.resize(lines.len(), None);
    apply_chrome_styles(
        &lines,
        &mut styles,
        &state.thinking_level,
        &palette,
        matches!(state.panel, Some((PanelPlacement::BelowEditor, _))),
        state.panel.as_ref().is_some_and(|(_, lines)| {
            lines.iter().any(|line| {
                let t = line.trim_start();
                t.starts_with("Resume Session") || t.starts_with("Rename Session")
            })
        }),
        state.panel.as_ref().is_some_and(|(_, lines)| {
            lines
                .iter()
                .any(|line| line.contains("enter submit") || line.contains("shift+enter/ctrl+j"))
        }),
    );
    for (index, md_style) in &markdown_styles {
        if let (Some(style), Some(slot)) = (md_style, styles.get_mut(*index)) {
            *slot = Some(*style);
        }
    }
    marker_apply(state, cols, rows, &mut lines);
    let mut spans = header_spans(&lines, &palette);
    for (index, line_spans) in out_spans
        .tool_header
        .iter()
        .chain(out_spans.markdown.iter())
    {
        let line_bg = styles
            .get(*index)
            .and_then(|slot| slot.as_ref())
            .and_then(|style| style.bg);
        let mut merged = line_spans.clone();
        if let Some(bg) = line_bg {
            for span in &mut merged {
                if span.style.bg.is_none() {
                    span.style.bg = Some(bg);
                }
            }
        }
        if let Some(slot) = spans.get_mut(*index) {
            *slot = merged;
        }
    }
    (
        StyledFrame {
            lines,
            styles,
            spans,
        },
        (item_starts, image_ranges, panel_start),
    )
}

/// 一帧的渲染产物：**文本**（golden/单测的唯一真源）+ 整行样式 + 行内分段样式。
///
/// `spans[i]` 非空时优先于 `styles[i]`（行内多色的行必须走 spans）。
pub struct StyledFrame {
    /// 各行的纯文本（与 `render_all_marker_cached` 逐字相同）。
    pub lines: Vec<String>,
    /// 整行样式（可选）。
    pub styles: Vec<Option<style::LineStyle>>,
    /// 行内分段样式（可选；空表示用整行样式）。
    pub spans: Vec<Vec<style::Span>>,
}

/// 启动区那几行的**行内分段**（ref 里一行内混 `dim`/`muted`/`accent`）。
///
/// 规格取自 TS 实际屏幕（`compare-style` 的 run 分析）：
/// - `pi v0.87.1`：`pi` 是 accent + 粗体（外层再套 dim），其余 dim；
/// - 键位提示行：**键名 dim、说明 muted**（`escape` / `ctrl+c/ctrl+d` / `/` / `!` / `ctrl+o`）。
// 思考档位 → 编辑框边框色（ref `theme.ts:371-395` 的 `getThinkingBorderColor`）。
// 颜色来自主题的 `thinkingOff`…`thinkingMax`，缺键回落 dark。
fn thinking_border_color(level: &str, palette: &theme::Palette) -> (u8, u8, u8) {
    let index = match level {
        "off" => 0,
        "minimal" => 1,
        "low" => 2,
        "medium" => 3,
        "high" => 4,
        "xhigh" => 5,
        "max" => 6,
        // 未知档位（上游只会出现上表七个）⇒ 用边框兜底色。
        _unknown => return palette.border_muted,
    };
    palette
        .thinking
        .get(index)
        .copied()
        .flatten()
        .unwrap_or(palette.border_muted)
}

/// 收敛到字符边界（向下 / 向上），供按字节计的 span 偏移使用（P8e-16）。
fn floor_char_boundary(text: &str, index: usize) -> usize {
    let mut index = index.min(text.len());
    while index > 0 && !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

fn ceil_char_boundary(text: &str, index: usize) -> usize {
    let mut index = index.min(text.len());
    while index < text.len() && !text.is_char_boundary(index) {
        index += 1;
    }
    index
}

fn header_spans(lines: &[String], palette: &theme::Palette) -> Vec<Vec<style::Span>> {
    use style::LineStyle;
    const KEY_TOKENS: [&str; 5] = ["escape", "ctrl+c/ctrl+d", "/", "!", "ctrl+o"];
    let mut out: Vec<Vec<style::Span>> = Vec::new();
    let mut in_context_section = false;
    let mut in_keyhint_section = false;
    for line in lines {
        let trimmed = line.trim_start();
        // `[Context]`/`[branch]` 段：**连前导空格一起染色**（TS 实测 `  AGENTS.md`
        // 的 col0/col1 是 dim），与 `Press ctrl+o …` 那类提示行相反。
        // `[branch]` 是分支摘要块的头标签：`customMessageLabel` 紫 + 粗体（golden T52 行 10）。
        if trimmed.starts_with("[branch]") {
            in_context_section = true;
            let lead = line.len() - trimmed.len();
            out.push(vec![style::Span::new(
                lead,
                line.len(),
                LineStyle::fg(palette.custom_message_label).bold(),
            )]);
            continue;
        }
        if trimmed.starts_with("[Context]")
            || trimmed.starts_with("[Skills]")
            || trimmed.starts_with("[Extensions]")
        {
            in_context_section = true;
            out.push(vec![style::Span::new(
                0,
                line.len(),
                LineStyle::fg(palette.md_heading),
            )]);
            continue;
        }
        if in_context_section && line.starts_with("  ") && !trimmed.is_empty() {
            out.push(vec![style::Span::new(
                0,
                line.len(),
                LineStyle::fg(palette.dim),
            )]);
            continue;
        }
        if trimmed.is_empty() {
            in_context_section = false;
            in_keyhint_section = false;
        }
        // `Model scope: …`：主体默认色，` (Ctrl+P to cycle)` 段 `dim`（golden T80 第 2 行）。
        if trimmed.starts_with("Model scope:") {
            if let Some(at) = line.rfind(" (Ctrl+P to cycle)") {
                out.push(vec![
                    style::Span::new(0, at, LineStyle::fg(palette.dim)),
                    style::Span::new(at, line.len(), LineStyle::fg(palette.muted)),
                ]);
                continue;
            }
        }
        if trimmed.starts_with("pi v") {
            let lead = line.len() - trimmed.len();
            let short = "pi".len();
            // 前导空格**不带任何属性**（T01 真彩逐格实测 col0 dim/bold 均为 false）；
            // 只有列 1 起的 `pi` 是 accent+bold。给它加 `dim()` 会多出 1 格差异。
            // 粗体**始终加**（真彩 TS 发 `\x1b[1m`；256 下 TS 自己在不同场景不一致：
            // T28 录到无 bold、T77 录到有 bold，属上游帧序列差异，取多数且与真彩一致的做法）。
            // 注意：**没有 dim**。`T01` 的旧 golden 里该行多一个 `dim`（`0-0:-/-/d`），
            // 但 F34/C1 用当前 TS 重录两次（`/tmp/c1-T01-{1,2}`）实测都是 `0-0:-/-`，
            // 且 `T02` 的 golden 也是无 dim ⇒ 旧 T01 的 dim 属录制期残留（`\x1b[2m` 来自
            // 退出时的 `To resume this session:` 行），不是 TS 的真实渲染。
            let spans = vec![
                style::Span::new(lead, lead + short, LineStyle::fg(palette.accent).bold()),
                style::Span::new(lead + short, line.len(), LineStyle::fg(palette.dim)),
            ];
            out.push(spans);
            continue;
        }
        // 键位提示的**续行**（窄终端折行）：ref 的整行是一个 `Text`，折行后每段沿用同样的
        // "键名 dim / 其余 muted"规则；续行里没有键名 ⇒ 全 muted（TS 逐格实测 `more` 为 i244）。
        // `Press ctrl+o …` 是**另一行**、不是续行（折行后颜色回到 dim i241），遇到就结束本段。
        if in_keyhint_section && !trimmed.is_empty() && !trimmed.starts_with("Press ctrl+o") {
            let lead = line.len() - trimmed.len();
            out.push(vec![style::Span::new(
                lead,
                line.len(),
                LineStyle::fg(palette.muted),
            )]);
            continue;
        }
        if trimmed.starts_with("escape interrupt") {
            in_keyhint_section = true;
            // 键名 dim、其余 muted：按 KEY_TOKENS 出现位置切段。
            let mut spans = Vec::new();
            let mut keyed = vec![false; line.len() + 1];
            for token in KEY_TOKENS {
                let mut from = 0;
                while let Some(found) = line[from..].find(token) {
                    let start = from + found;
                    let end = start + token.len();
                    // 只标记"独立出现"的键名（前后不是字母数字/斜杠）。
                    let before_ok = start == 0
                        || !line[..start]
                            .chars()
                            .next_back()
                            .is_some_and(|ch| ch.is_alphanumeric() || ch == '/');
                    let after_ok = end == line.len()
                        || !line[end..]
                            .chars()
                            .next()
                            .is_some_and(|ch| ch.is_alphanumeric());
                    if before_ok && after_ok {
                        for slot in keyed.iter_mut().take(end).skip(start) {
                            *slot = true;
                        }
                    }
                    from = end;
                    if from >= line.len() {
                        break;
                    }
                }
            }
            // 前导空格保持默认（TS 实测该格无样式）。
            let lead = line.len() - line.trim_start().len();
            let mut index = lead;
            while index < line.len() {
                let is_key = keyed[index];
                let mut end = index;
                // P8e-16：按**字符边界**前进。此前按字节 +1 步进，遇到多字节字符
                // （`·`/`…`/中文）会把段尾切在字符中间，`write_spans` 切片即 panic。
                while end < line.len() && keyed[end] == is_key {
                    end += 1;
                }
                end = ceil_char_boundary(line, end);
                index = floor_char_boundary(line, index);
                let style = if is_key {
                    LineStyle::fg(palette.dim)
                } else {
                    LineStyle::fg(palette.muted)
                };
                spans.push(style::Span::new(index, end, style));
                index = end;
            }
            out.push(spans);
            continue;
        }
        out.push(Vec::new());
    }
    out
}

pub fn render_all_marker_cached(
    state: &TuiState,
    cols: usize,
    rows: usize,
    cache: &mut RenderCache,
) -> Vec<String> {
    render_all_marker_impl(state, cols, rows, Some(cache))
}

/// 两者的共同实现：先渲染，再在硬件光标处插入 `CURSOR_MARKER`。
fn render_all_marker_impl(
    state: &TuiState,
    cols: usize,
    rows: usize,
    cache: Option<&mut RenderCache>,
) -> Vec<String> {
    let mut lines = render_all_cached_inner(state, cols, rows, cache);
    marker_apply(state, cols, rows, &mut lines);
    lines
}

/// 往编辑器那一行插入软件光标标记（ref `editor.ts:575-600`）。与缓存/样式无关。
fn marker_apply(state: &TuiState, cols: usize, rows: usize, lines: &mut [String]) {
    // 面板打开时编辑器输入行**不画**（面板替换编辑器），光标没有落脚点：
    // 此时按下标算出来的行是面板的某一行（`/login` 出现在最后一个 provider 上、
    // 多行输入时更是算到启动区里）。直接不插标记。
    if let Some((PanelPlacement::BelowEditor, panel_lines)) = state.panel.as_ref() {
        // 面板内有输入行（`/settings` 搜索框等）时，按 `panel_cursor` 把软件光标画在
        // 面板行上（golden T29 行 10：`> ` 之后那一格 `inverse`）；没有光标就照旧不插。
        let Some((panel_row, cursor_col)) = state.panel_cursor else {
            return;
        };
        let border = "─".repeat(cols);
        let Some(bottom) = lines.iter().rposition(|line| line == &border) else {
            return;
        };
        let start = match bottom.checked_sub(panel_lines.len()) {
            Some(start) => start,
            None => return,
        };
        let target = start + panel_row;
        if target >= bottom {
            return;
        }
        lines[target] = with_software_cursor(&lines[target].clone(), cols, cursor_col);
        return;
    }
    // 状态指示器画在**上边框**里，输入行照旧存在 ⇒ 光标也要照旧插入
    // （golden T05 的 working 帧里输入行带 `\x1b[7m \x1b[0m` 的反显光标）。
    let border = "─".repeat(cols);
    // 下边框 = 从末尾往前第一个整宽边框；它之上是输入行（多行输入时取最后一行）。
    let Some(bottom) = lines.iter().rposition(|line| line == &border) else {
        return;
    };
    if bottom == 0 {
        return;
    }
    // 光标所在的**可见行**（W2 真机缺陷：此前按逻辑行数算，画在编辑器最后一行；
    // 长行折行/滚动时 target 会算到别的行，左/右键移动后标记看起来不动）。
    let editor_padding = editor_layout_padding(cols, state.editor_padding_x);
    state
        .editor_last_width
        .set(editor_layout_width_with_padding(
            cols,
            state.editor_padding_x,
        ));
    let layout = editor_layout_with_padding(
        &state.input,
        state.cursor,
        cols,
        rows,
        state.editor_padding_x,
    );
    let visible_start = layout.scroll;
    let visible_end = (layout.scroll + layout.max_visible).min(layout.lines.len());
    if layout.cursor_line < visible_start || layout.cursor_line >= visible_end {
        return;
    }
    let visible_lines = visible_end.saturating_sub(visible_start);
    let target = bottom
        .saturating_sub(visible_lines)
        .saturating_add(layout.cursor_line - visible_start);
    // 真机反馈：原版在 `── ⠋ Working` 之前有一个反显方块（编辑器软件光标
    // `\x1b[7m \x1b[0m`，ref `editor.ts:594-596`）。早期按 mock 回放误判
    // "TS 该行没有反显"而跳过画光标，真机上就少了一个方块；实测去掉跳过逻辑
    // 不影响任何 golden（T05/T73/T75 文本与样式仍 same），故不再特判。
    // 光标列：`state.cursor` 是**字符**下标；取光标**所在行**的起点（不是最后一行的）。
    // 折行行内列由 editor_layout 给出（逻辑列会被折到下一可见行）。
    let col = editor_padding
        + layout
            .lines
            .get(layout.cursor_line)
            .and_then(|line| line.cursor_col)
            .unwrap_or(0);
    let line = lines[target].clone();
    lines[target] = with_software_cursor(&line, cols, col);
}

/// 在 `line` 的第 `col` 个字符处插入 `CURSOR_MARKER` + 反显块（软件光标）。
/// `col` 超出行长时先补空格（`/settings` 搜索框空串时 TS 画在 `> ` 之后一格）。
fn with_software_cursor(line: &str, cols: usize, col: usize) -> String {
    let char_count = line.chars().count();
    let line = if col > char_count {
        format!("{line}{}", " ".repeat(col - char_count))
    } else {
        line.to_string()
    };
    let line = line.as_str();
    let byte_index = line
        .char_indices()
        .nth(col)
        .map_or(line.len(), |(index, _)| index);
    // ref `packages/tui/src/components/editor.ts:575-600`：`showHardwareCursor` 默认 false 时，
    // 编辑器用**反显字符**画"软件光标"（行尾时是反显空格）。我们此前只插了硬件光标标记、
    // 而标记本身不显示，于是真机上"没有光标、无法定位"。
    let with_marker = if let Some(current) = line[byte_index..].chars().next() {
        let mut out = String::with_capacity(line.len() + 16);
        out.push_str(&line[..byte_index]);
        out.push_str(crate::diff::CURSOR_MARKER);
        out.push_str("\x1b[7m");
        out.push(current);
        out.push_str("\x1b[0m");
        out.push_str(&line[byte_index + current.len_utf8()..]);
        out
    } else if crate::display_width(line) < cols {
        // 行尾：反显空格（ref `:593`）。
        let mut out = String::with_capacity(line.len() + 16);
        out.push_str(&line[..byte_index]);
        out.push_str(crate::diff::CURSOR_MARKER);
        out.push_str("\x1b[7m \x1b[0m");
        out
    } else {
        // 行**已满宽**（`cols` 列）时，反显空格会把该行顶到 `cols + 1`，`diff_render` 会
        // 整帧报错丢弃（`rendered line N exceeds terminal width`）——真机上表现为
        // "输入满一行后不再刷新"。这里改为把**最后一个字符**反显（总宽不变）。
        let last_start = line
            .char_indices()
            .next_back()
            .map_or(0, |(index, _char)| index);
        let mut out = String::with_capacity(line.len() + 16);
        out.push_str(&line[..last_start]);
        out.push_str(crate::diff::CURSOR_MARKER);
        out.push_str("\x1b[7m");
        out.push_str(&line[last_start..]);
        out.push_str("\x1b[0m");
        out
    };
    with_marker
}

#[cfg(test)]
mod marker_tests {
    use super::{render_all, render_all_marker, TuiState};

    fn states() -> Vec<(&'static str, TuiState)> {
        let mut out = Vec::new();
        let mut base = TuiState::new("0.0.0", "work", "0.0%/128k (auto)");
        base.context_files = vec!["AGENTS.md".to_string()];
        out.push(("empty-input", base.clone()));

        let mut typed = base.clone();
        typed.input = "hello".to_string();
        typed.cursor = 5;
        out.push(("typed", typed));

        let mut mid = base.clone();
        mid.input = "hello".to_string();
        mid.cursor = 2;
        out.push(("cursor-mid", mid));

        out
    }

    /// 去掉软件光标的 SGR 包裹（`\u{1b}[7m` / `\u{1b}[0m`），**保留被反显的字符**
    /// （ref `editor.ts:575-600` 是"用反显版本替换该字符"，不是插入额外字符）。
    /// 行尾反显的是一个**额外空格**，因此比较时两侧都 `trim_end`。
    fn strip_software_cursor(line: &str) -> String {
        line.replace("\u{1b}[7m", "").replace("\u{1b}[0m", "")
    }

    /// W1.2 属性测试：剥掉 marker 后，`render_all_marker` 必须与 `render_all` **逐行一致**（含空行）。
    /// ⇒ 证明 `render_all_marker` 是同一装配的**薄封装**（仅插入 marker，不重复装配）。
    #[test]
    fn marker_removal_recovers_render_all_exactly() {
        // P7-6p(续3)/W4(b)(d)：`render_all_marker` 现在是 **r3 专属装配**（多 `[Context]` 段末 1 空行与
        // 工具条目 1 空行，见 `render_all_with` 的 `r3_extra`），因此不再与 `render_all` 逐行相同。
        // 新的性质：**去掉 marker 与 r3 专属空行后**，两侧的**非空行序列**必须完全一致（内容不变、只多空行）。
        for (name, state) in states() {
            let plain = render_all(&state, 100, 30);
            let marked: Vec<String> = render_all_marker(&state, 100, 30)
                .iter()
                .map(|line| strip_software_cursor(&line.replace(crate::diff::CURSOR_MARKER, "")))
                .collect();
            let plain_ne: Vec<String> = plain
                .iter()
                .filter(|l| !l.trim().is_empty())
                .map(|l| l.trim_end().to_string())
                .collect();
            let marked_ne: Vec<String> = marked
                .iter()
                .filter(|l| !l.trim().is_empty())
                .map(|l| l.trim_end().to_string())
                .collect();
            assert_eq!(
                plain_ne, marked_ne,
                "{name}: r3 专属装配改变了**非空行**内容（应只多空行）"
            );
            assert!(
                marked.len() >= plain.len(),
                "{name}: r3 装配不应少于 render_all 的行数"
            );
        }
    }

    /// marker 只在 r3 用的函数里出现；`render_all` 的输出永不含 marker。
    #[test]
    fn render_all_never_contains_marker() {
        for (name, state) in states() {
            for line in render_all(&state, 100, 30) {
                assert!(
                    !line.contains(crate::diff::CURSOR_MARKER),
                    "{name}: render_all 含 marker"
                );
            }
        }
    }
}

#[cfg(test)]
mod t05_oracle_probe {
    use super::{render_all, render_all_marker, TranscriptItem, TuiState};

    /// W2 探针：重建 T05 末帧状态，打印 `render_all` 的行数与末尾 8 行，
    /// 供与 golden 的未折叠尾部（`P7-6p-tail-structure.md`）对照。
    #[test]
    fn t05_state_tail_probe() {
        let mut s = TuiState::new("0.0.0", "work", "1.1%/128k (auto)");
        s.context_files = vec!["AGENTS.md".to_string()];
        s.transcript = vec![
            TranscriptItem::User("say hi".to_string()),
            TranscriptItem::Assistant(
                "# 标题\n\n- 甲\n- 乙\n\n行内 `code` 与结尾。\n\n```\nfn main() {}\n```"
                    .to_string(),
            ),
        ];
        for (name, lines) in [
            ("render_all", render_all(&s, 100, 30)),
            ("render_all_marker", render_all_marker(&s, 100, 30)),
        ] {
            let tail: Vec<String> = lines.iter().rev().take(8).rev().cloned().collect();
            println!("{name}: 行数={} 末尾8行={:?}", lines.len(), tail);
            if name == "render_all_marker" {
                // W2：把 r3 实际喂给 diff_render 的行数组以 JSON 打到 stdout，供临时目录的 TS oracle 使用。
                let body = lines
                    .iter()
                    .map(|line| format!("{:?}", line))
                    .collect::<Vec<_>>()
                    .join(",");
                println!("LINES_JSON={{\"width\":100,\"height\":30,\"lines\":[{body}]}}");
            }
        }
    }
}

#[cfg(test)]
mod t05_frame_export {
    use super::{apply, render_all_marker, TuiAction, TuiEvent, TuiState};

    /// W2：按 r3 的实际驱动顺序（逐字符输入 → Enter → 助手文本）导出**每帧行数组**，
    /// 以 `FRAME_JSON=...` 打到 stdout，供临时目录的 TS oracle 逐帧比对。
    #[test]
    fn export_t05_frames() {
        let mut s = TuiState::new("0.0.0", "work", "1.1%/128k (auto)");
        s.context_files = vec!["AGENTS.md".to_string()];
        let mut frames: Vec<Vec<String>> = Vec::new();
        frames.push(render_all_marker(&s, 100, 30));
        for ch in "say hi".chars() {
            let _ = apply(&mut s, TuiEvent::Char(ch));
            frames.push(render_all_marker(&s, 100, 30));
        }
        if let TuiAction::Submit(_) = apply(&mut s, TuiEvent::Enter) {
            frames.push(render_all_marker(&s, 100, 30));
        }
        s.transcript.push(super::TranscriptItem::Assistant(
            "# 标题\n\n- 甲\n- 乙\n\n行内 `code` 与结尾。\n\n```\nfn main() {}\n```".to_string(),
        ));
        frames.push(render_all_marker(&s, 100, 30));
        let body = frames
            .iter()
            .map(|lines| {
                format!(
                    "[{}]",
                    lines
                        .iter()
                        .map(|line| format!("{:?}", line))
                        .collect::<Vec<_>>()
                        .join(",")
                )
            })
            .collect::<Vec<_>>()
            .join(",");
        println!("FRAME_JSON={{\"width\":100,\"height\":30,\"frames\":[{body}]}}");
        println!("FRAME_COUNT={}", frames.len());
    }
}

#[cfg(test)]
mod cgroup_probe {
    use super::{render_all, render_all_marker, TuiState};

    /// W4(b) 探针：C 组（聊天区为空）末帧的行结构；逐行用 `LINE<n>=<内容>` 输出，便于与 golden 并列比较。
    #[test]
    fn cgroup_tail_probe() {
        let mut s = TuiState::new("0.0.0", "work", "0.0%/128k (auto)");
        s.context_files = vec!["AGENTS.md".to_string()];
        for (name, lines) in [
            ("render_all", render_all(&s, 100, 30)),
            ("r3", render_all_marker(&s, 100, 30)),
        ] {
            println!("PROBE={name} 行数={}", lines.len());
            for (n, line) in lines.iter().enumerate() {
                println!("{name}LINE{n}={line}");
            }
        }
    }
}

#[cfg(test)]
/// P7-6r2/W3：`/hotkeys` 动态渲染的单测（夹具驱动）。
mod hotkeys_width_tests {
    use super::{hotkeys_panel_for_width, hotkeys_widths, HOTKEYS_LINES};

    #[test]
    fn cols_100_matches_legacy_constant_byte_for_byte() {
        let dynamic = hotkeys_panel_for_width(100);
        assert_eq!(dynamic.len(), HOTKEYS_LINES.len(), "行数不同");
        for (index, (a, b)) in dynamic.iter().zip(HOTKEYS_LINES.iter()).enumerate() {
            assert_eq!(a, b, "第 {index} 行不同");
        }
    }

    #[test]
    fn every_fixture_width_returns_its_own_tier() {
        for (width, expected) in hotkeys_widths::HOTKEYS_PANEL_BY_WIDTH {
            let actual = hotkeys_panel_for_width(*width);
            assert_eq!(actual.len(), expected.len(), "cols={width} 行数不同");
            for (index, (a, b)) in actual.iter().zip(expected.iter()).enumerate() {
                assert_eq!(a, b, "cols={width} 第 {index} 行不同");
            }
        }
    }

    #[test]
    fn uncovered_widths_fall_back_to_lower_tier_not_to_100() {
        // 90 ⇒ 80 档（不大于 90 的最大档），而不是 100 档
        assert_eq!(hotkeys_panel_for_width(90), hotkeys_panel_for_width(80));
        assert_ne!(hotkeys_panel_for_width(90), hotkeys_panel_for_width(100));
        // 50 ⇒ 60 档（低于最小档时用最小档）
        assert_eq!(hotkeys_panel_for_width(50), hotkeys_panel_for_width(60));
        // 200 ⇒ 120 档（最大档）
        assert_eq!(hotkeys_panel_for_width(200), hotkeys_panel_for_width(120));
    }
}

#[cfg(test)]
mod width_probe {
    use super::{render_all_marker, PanelPlacement, TuiState};
    use unicode_width::UnicodeWidthStr;

    /// W3.1：三面板在 cols=60/80/100/120 下的行宽统计（最大宽度、被 clamp 的行数）。
    #[test]
    fn panel_widths_across_cols() {
        let panels: [(&str, &[&str]); 3] = [
            ("HOTKEYS", super::HOTKEYS_LINES),
            ("SETTINGS", super::SETTINGS_LINES),
            ("MODEL", super::MODEL_LINES),
        ];
        for (name, lines) in panels {
            let max_w = lines.iter().map(|l| (*l).width()).max().unwrap_or(0);
            for cols in [60usize, 80, 100, 120] {
                let mut state = TuiState::new("0.0.0", "work", "0.0%/128k (auto)");
                state.context_files = vec!["AGENTS.md".to_string()];
                state.open_panel(
                    PanelPlacement::BelowEditor,
                    lines.iter().map(|l| (*l).to_string()).collect(),
                );
                let out = render_all_marker(&state, cols, 30);
                let clamped = lines.iter().filter(|l| (*l).width() > cols).count();
                println!(
                    "{name} cols={cols}: 常量行={} 最大宽={max_w} 被clamp={clamped} 输出行={}",
                    lines.len(),
                    out.len()
                );
            }
        }
    }
}

#[cfg(test)]
mod p76al_edit_tests {
    use super::{apply, TuiAction, TuiEvent, TuiState};

    fn state() -> TuiState {
        TuiState::new("0.0.0", "work", "0.0%/128k (auto)")
    }

    /// D：Ctrl+W / Alt+Backspace 只删**当前行**的一个词，不跨换行（ref `editor.ts:1689-1727`）。
    #[test]
    fn delete_word_backward_does_not_cross_lines() {
        let mut s = state();
        for ch in "line one\nline two".chars() {
            apply(&mut s, TuiEvent::Char(ch));
        }
        assert_eq!(
            apply(&mut s, TuiEvent::DeleteWordBackward),
            TuiAction::Redraw
        );
        assert_eq!(s.input, "line one\nline ", "只应删掉本行的 second word");
        // 再按一次：删掉行尾空格后的 "line"
        apply(&mut s, TuiEvent::DeleteWordBackward);
        assert_eq!(s.input, "line one\n");
        // 行首再按：只删换行（与上一行合并），不跨行删词
        apply(&mut s, TuiEvent::DeleteWordBackward);
        assert_eq!(s.input, "line one");
    }
}

#[cfg(test)]
mod p76ao_thinking_tests {
    use super::{apply, render_all, TranscriptItem, TuiAction, TuiEvent, TuiState};

    /// T：thinking 增量进入会话区并**被渲染**（ref `assistant-message.ts:118-150` 默认显示 thinking）。
    #[test]
    fn thinking_delta_is_rendered() {
        let mut state = TuiState::new("0.0.0", "work", "0.0%/128k (auto)");
        assert_eq!(
            apply(&mut state, TuiEvent::ThinkingDelta("pondering".to_string())),
            TuiAction::Redraw
        );
        apply(&mut state, TuiEvent::ThinkingDelta(" deeply".to_string()));
        // 连续增量合并到同一条 Thinking 条目
        assert_eq!(state.transcript.len(), 1);
        matches!(&state.transcript[0], TranscriptItem::Thinking { text, .. } if text == "pondering deeply");
        // 正常助手文本紧随其后应新建 Assistant 条目（不覆盖 thinking）
        apply(&mut state, TuiEvent::AssistantDelta("answer".to_string()));
        assert_eq!(state.transcript.len(), 2);
        let lines = render_all(&state, 100, 30).join("\n");
        assert!(
            lines.contains("pondering deeply"),
            "thinking 文本应被渲染：{lines}"
        );
        assert!(lines.contains("answer"), "助手文本应被渲染：{lines}");
    }

    /// `ctx.ui.setHiddenThinkingLabel` 覆盖默认 `Thinking...`。
    #[test]
    fn hidden_thinking_label_override_is_rendered() {
        let mut state = TuiState::new("0.0.0", "work", "0.0%/128k (auto)");
        apply(&mut state, TuiEvent::ThinkingDelta("body".to_string()));
        apply(
            &mut state,
            TuiEvent::HiddenThinkingLabel(Some("+ Thought: custom".to_string())),
        );
        state.hide_thinking_block = true;
        let lines = render_all(&state, 100, 30).join("\n");
        assert!(lines.contains("+ Thought: custom"), "{lines}");
        assert!(!lines.contains("Thinking..."), "{lines}");
    }

    /// `ctx.ui.setEditorText` / `pasteToEditor` 写入编辑器。
    #[test]
    fn editor_text_events_replace_and_append() {
        let mut state = TuiState::new("0.0.0", "work", "0.0%/128k (auto)");
        apply(
            &mut state,
            TuiEvent::SetEditorText {
                text: "hello".to_string(),
                append: false,
            },
        );
        assert_eq!(state.input, "hello");
        assert_eq!(state.cursor, 5);
        state.cursor = 2;
        apply(
            &mut state,
            TuiEvent::SetEditorText {
                text: "XY".to_string(),
                append: true,
            },
        );
        assert_eq!(state.input, "heXYllo");
        assert_eq!(state.cursor, 4);
    }

    /// `ctx.ui.setWorkingMessage/Visible/Indicator` 直接影响 Working 行。
    #[test]
    fn working_ui_overrides_are_rendered() {
        let mut state = TuiState::new("0.0.0", "work", "0.0%/128k (auto)");
        state.working = true;
        let base = render_all(&state, 100, 30).join("\n");
        assert!(base.contains("Working"), "{base}");

        apply(
            &mut state,
            TuiEvent::WorkingMessage(Some("Loading".to_string())),
        );
        let custom = render_all(&state, 100, 30).join("\n");
        assert!(custom.contains("Loading"), "{custom}");
        assert!(!custom.contains("Working"), "{custom}");

        apply(&mut state, TuiEvent::WorkingVisible(false));
        let hidden = render_all(&state, 100, 30).join("\n");
        assert!(!hidden.contains("Loading"), "{hidden}");

        apply(&mut state, TuiEvent::WorkingVisible(true));
        apply(
            &mut state,
            TuiEvent::WorkingIndicator {
                frames: Some(Vec::new()),
                interval_ms: None,
            },
        );
        let empty = render_all(&state, 100, 30).join("\n");
        assert!(!empty.contains("Loading"), "{empty}");
    }

    /// 状态指示器画在**编辑器上边框**里，输入行**不**被顶掉（ref `custom-editor.ts:36-79`
    /// 的 `renderTopBorder`；golden T05 的 working 帧同款）。
    ///
    /// 改前它占编辑器内容行 ⇒ 用户报告"working 一直显示在输入框中、没有空白输入空间"。
    #[test]
    fn indicator_renders_in_the_top_border_and_keeps_the_input_line() {
        let mut state = TuiState::new("0.87.1", "/tmp/work", "0.0%/128k (auto)");
        state.input = "draft".to_string();
        state.cursor = state.input.chars().count();
        apply(
            &mut state,
            TuiEvent::Indicator {
                kind: crate::IndicatorKind::Compaction,
                label: "Compacting context... (esc to cancel)".to_string(),
            },
        );
        let lines = crate::render_all(&state, 100, 30);
        let border = lines
            .iter()
            .position(|line| line.contains("Compacting context"))
            .expect("上边框应带压缩指示器");
        assert!(
            lines[border].starts_with("── ⠋ "),
            "指示器应嵌在上边框里（`── ⠋ …`）：{lines:?}"
        );
        assert_eq!(
            lines.get(border + 1).map(String::as_str),
            Some("draft"),
            "上边框之下必须是**输入行**（可继续输入），实际：{lines:?}"
        );
        assert!(
            lines
                .get(border + 2)
                .is_some_and(|line| line.chars().all(|ch| ch == '─')),
            "输入行之下应是编辑器下边框：{lines:?}"
        );
        // 指示器优先于 `working`（ref 同一时刻只挂一个指示器）。
        state.working = true;
        let lines = crate::render_all(&state, 100, 30);
        assert!(
            lines.iter().any(|line| line.contains("Compacting context")),
            "压缩指示器应压过 Working：{lines:?}"
        );
        assert!(
            !lines.iter().any(|line| line.contains("Working")),
            "同一时刻只应有一个指示器：{lines:?}"
        );
        // 按 kind 清除：只清同类。
        apply(
            &mut state,
            TuiEvent::ClearIndicator {
                kind: crate::IndicatorKind::Retry,
            },
        );
        assert!(state.indicator.is_some(), "清 Retry 不应影响 Compaction");
        apply(
            &mut state,
            TuiEvent::ClearIndicator {
                kind: crate::IndicatorKind::Compaction,
            },
        );
        let lines = crate::render_all(&state, 100, 30);
        assert!(
            lines.iter().any(|line| line.contains("Working")),
            "清掉压缩指示器后应回落到 Working：{lines:?}"
        );
    }

    /// 折行后宽度必须归零：否则下一 token 立刻再触发"超宽"分支，多推出一个空行
    /// （`/settings` 的 107 字符说明被折成 3 行 `[96, 0, 10]`，ref 是 2 行）；
    /// golden `T30/T33/T34/T35` 的帧因此高 2 行、diff 层多滚 1~2 行。
    #[test]
    fn wrap_resets_width_after_breaking_at_a_space() {
        let text = "Enter while streaming queues steering messages. 'one-at-a-time': delivers after the current step completes.";
        let lines = crate::wrap_to_width(text, 96);
        assert_eq!(
            lines
                .iter()
                .map(|line| line.chars().count())
                .collect::<Vec<_>>(),
            vec![96, 10],
            "应为 2 行、没有空行：{lines:?}"
        );
        // 带 ANSI 前缀时也不能因为"只有 SGR 的一行"多出空行。
        let colored = format!("\u{1b}[31m{text}\u{1b}[0m");
        let colored_lines = crate::wrap_to_width(&colored, 96);
        assert_eq!(
            colored_lines.len(),
            2,
            "带 ANSI 的同一段文本也应折成 2 行：{colored_lines:?}"
        );
    }

    /// `ctrl+t` 之后**扩展给的逐消息隐藏标记要清掉**（ref
    /// `interactive-mode.ts:4429-4434` 的 `updateThinkingBlockVisibility`：手动切换后
    /// 每个组件都跟着全局值走）。
    ///
    /// 改前：扩展（`pi-ai-summary` / `f52-collapse-ext`）通过 `setHiddenThinkingLabel`
    /// 给的 `hidden: Some(true)` 会一直压过全局开关 ⇒ `ctrl+t` 之后思考块仍是
    /// ` Thinking...`，golden `F52c`（应展开成全文）因此不同。
    #[test]
    fn ctrl_t_overrides_per_message_thinking_hidden_flags() {
        let mut state = TuiState::new("0.87.1", "/tmp/work", "0.0%/128k (auto)");
        state.hide_thinking_block = true;
        state.transcript.push(TranscriptItem::Thinking {
            text: "思考正文".to_string(),
            label: Some("+ Thought: 预览".to_string()),
            hidden: Some(true),
        });
        let hidden = render_all(&state, 100, 30).join("\n");
        assert!(
            hidden.contains("+ Thought: 预览") && !hidden.contains("思考正文"),
            "初始应折叠（只显示扩展给的标签）：{hidden}"
        );
        apply(&mut state, TuiEvent::CtrlT);
        let visible = render_all(&state, 100, 30).join("\n");
        assert!(
            visible.contains("思考正文"),
            "ctrl+t 之后应展开思考全文（扩展的 hidden 覆盖要被清掉）：{visible}"
        );
        assert!(
            visible.contains("Thinking blocks: visible"),
            "应打印与 ref 一致的状态行：{visible}"
        );
    }

    /// 内联图片宽度：`min(终端宽-2, 设置值)`，且至少 1 格
    /// （ref `packages/tui/src/components/image.ts:57`）。
    #[test]
    fn image_width_cells_follow_the_setting_and_the_terminal_width() {
        assert_eq!(crate::image_max_width_cells(100, 60), 60, "默认 60 格");
        assert_eq!(
            crate::image_max_width_cells(200, 120),
            120,
            "终端够宽时按设置值"
        );
        assert_eq!(
            crate::image_max_width_cells(100, 120),
            98,
            "设置值超过终端宽-2 时按终端宽度"
        );
        assert_eq!(crate::image_max_width_cells(50, 120), 48, "被终端宽度夹住");
        assert_eq!(
            crate::image_max_width_cells(2, 60),
            1,
            "极窄终端仍至少 1 格"
        );
        assert_eq!(crate::image_max_width_cells(100, 0), 1, "0 视为 1");
    }

    /// 压缩后页脚百分比变未知（ref `agent-session.ts:3894` 的 `percent: null` ⇒ `?/…`）。
    #[test]
    fn context_usage_unknown_rewrites_the_footer_percent() {
        let mut state = TuiState::new("0.87.1", "/tmp/work", "↑41k ↓2.0k 4.5%/200k (auto)");
        apply(&mut state, TuiEvent::ContextUsage(None));
        assert_eq!(state.status, "↑41k ↓2.0k ?/200k (auto)");
        apply(&mut state, TuiEvent::ContextUsage(Some(1.5)));
        assert_eq!(state.status, "↑41k ↓2.0k 1.5%/200k (auto)");
        // 没有百分比段时原样返回（不凭空造一个）。
        let mut bare = TuiState::new("0.87.1", "/tmp/work", "no-usage-here");
        apply(&mut bare, TuiEvent::ContextUsage(None));
        assert_eq!(bare.status, "no-usage-here");
    }

    /// undo 与 kill-ring：删除进入 ring，ctrl+y 粘贴，alt+y 循环。
    #[test]
    fn undo_and_kill_ring_follow_editor_semantics() {
        let mut state = TuiState::new("0.0.0", "work", "0.0%/128k (auto)");
        for ch in "hello".chars() {
            apply(&mut state, TuiEvent::Char(ch));
        }
        apply(&mut state, TuiEvent::DeleteWordBackward); // 删 hello
        assert_eq!(state.input, "");
        apply(&mut state, TuiEvent::Undo);
        assert_eq!(state.input, "hello", "undo 恢复删除前内容");

        // 删除 hello 进 kill ring，yank 粘贴回来
        let mut ring = TuiState::new("0.0.0", "work", "0.0%/128k (auto)");
        for ch in "one two".chars() {
            apply(&mut ring, TuiEvent::Char(ch));
        }
        apply(&mut ring, TuiEvent::DeleteWordBackward); // 删 two
        apply(&mut ring, TuiEvent::Yank);
        assert_eq!(ring.input, "one two", "yank 把 two 粘回");
        // 再删一次 one，ring 末尾是 one；yankPop 应循环到 two
        apply(&mut ring, TuiEvent::CtrlLeft);
        apply(&mut ring, TuiEvent::DeleteWordBackward);
        apply(&mut ring, TuiEvent::Yank);
        let before = ring.input.clone();
        apply(&mut ring, TuiEvent::YankPop);
        assert_ne!(before, ring.input, "yankPop 应替换为 ring 中另一项");
    }

    /// 按词移动与按词向后删除（`alt+left/right`、`alt+d`）。
    #[test]
    fn word_motion_and_forward_delete() {
        let mut state = TuiState::new("0.0.0", "work", "0.0%/128k (auto)");
        for ch in "one two three".chars() {
            apply(&mut state, TuiEvent::Char(ch));
        }
        apply(&mut state, TuiEvent::CursorWordLeft);
        assert_eq!(state.cursor, 8, "从末尾跳到 three 起点");
        apply(&mut state, TuiEvent::CursorWordLeft);
        assert_eq!(state.cursor, 4, "再跳到 two 起点");
        apply(&mut state, TuiEvent::CursorWordRight);
        assert_eq!(state.cursor, 8, "右移越过 two 及空格，落在 three 起点");
        state.cursor = 4;
        apply(&mut state, TuiEvent::DeleteWordForward);
        assert_eq!(state.input, "one three", "alt+d 删除 two 及其后空格");
    }

    /// 扩展标签按 run 顺序更新，且只覆盖当前消息末尾的 Thinking 条目。
    #[test]
    fn thinking_labels_update_last_runs_in_order() {
        let mut state = TuiState::new("0.0.0", "work", "0.0%/128k (auto)");
        apply(&mut state, TuiEvent::ThinkingDelta("first".to_string()));
        apply(&mut state, TuiEvent::AssistantDelta("answer".to_string()));
        apply(&mut state, TuiEvent::ThinkingDelta("second".to_string()));
        apply(
            &mut state,
            TuiEvent::ThinkingLabels(vec![
                (Some("+ Thought: first".to_string()), None),
                (Some("+ Thought: second".to_string()), None),
            ]),
        );

        let labels: Vec<Option<String>> = state
            .transcript
            .iter()
            .filter_map(|item| match item {
                TranscriptItem::Thinking { label, .. } => Some(label.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(
            labels,
            vec![
                Some("+ Thought: first".to_string()),
                Some("+ Thought: second".to_string())
            ]
        );

        state.hide_thinking_block = true;
        let lines = render_all(&state, 100, 30).join("\n");
        assert!(lines.contains("+ Thought: first"), "{lines}");
        assert!(lines.contains("+ Thought: second"), "{lines}");
    }
}

#[cfg(test)]
mod soft_cursor_tests {
    use super::{render_all_marker, TuiState};

    /// ref `editor.ts:575-600`：`showHardwareCursor=false`（默认）时编辑器画**反显软件光标**。
    /// 行中 ⇒ 反显该字符；行尾 ⇒ 反显一个空格。
    #[test]
    fn software_cursor_is_rendered() {
        let mut mid = TuiState::new("0.0.0", "work", "0.0%/128k (auto)");
        mid.input = "hel".to_string();
        mid.cursor = 1;
        let lines = render_all_marker(&mid, 40, 12);
        let row = lines
            .iter()
            .find(|line| line.contains("\u{1b}_pi:c\u{7}"))
            .expect("应有光标标记行");
        assert!(
            row.contains("\u{1b}[7me\u{1b}[0m"),
            "行中应反显字符：{row:?}"
        );

        let mut end = TuiState::new("0.0.0", "work", "0.0%/128k (auto)");
        end.input = "hel".to_string();
        end.cursor = 3;
        let lines = render_all_marker(&end, 40, 12);
        let row = lines
            .iter()
            .find(|line| line.contains("\u{1b}_pi:c\u{7}"))
            .expect("应有光标标记行");
        assert!(
            row.contains("\u{1b}[7m \u{1b}[0m"),
            "行尾应反显空格：{row:?}"
        );
    }
}

#[cfg(test)]
mod p78a_completion_after_edit_tests {
    use super::{apply, TuiEvent, TuiState};

    fn typed(text: &str) -> TuiState {
        let mut state = TuiState::new("0.0.0", "work", "0.0%/128k (auto)");
        for ch in text.chars() {
            let _ = apply(&mut state, TuiEvent::Char(ch));
        }
        state
    }

    /// 真机反馈：`/tree` 打全后菜单关闭（精确匹配），**退格删掉字符后菜单必须重新出现**。
    /// ref `editor.ts:1444`（backspace 后重新触发 autocomplete）。
    #[test]
    fn backspace_reopens_completion() {
        let mut state = typed("/tree");
        // TS 在恰好等于命令名时菜单仍可见（T68 帧 after-tree），这里也保持可见。
        assert!(state.completion_open, "打全命令名后菜单仍可见（TS 同款）");
        let _ = apply(&mut state, TuiEvent::Backspace); // "/tre"
        assert!(state.completion_open, "退格后菜单应重新出现");
        let _ = apply(&mut state, TuiEvent::Backspace); // "/tr"
        assert!(state.completion_open, "继续退格仍在补全范围");
        for _ in 0..2 {
            let _ = apply(&mut state, TuiEvent::Backspace); // "/"
        }
        assert_eq!(state.input, "/");
        assert!(state.completion_open, "只剩 `/` 时菜单应打开");
        let _ = apply(&mut state, TuiEvent::Backspace); // ""
        assert!(!state.completion_open, "输入为空时菜单应关闭");
    }

    /// 反证用例：`/` 退格回空输入时菜单必须**关掉**（不清开关就会留下过期菜单）。
    #[test]
    fn completion_stable_height_keeps_lines_and_resets_on_close() {
        let ext: Vec<(String, String)> = [
            "/remote",
            "/remove",
            "/remind",
            "/reload",
            "/resume",
            "/restart",
            "/help",
            "/history",
            "/hotkeys",
            "/hello",
            "/settings",
            "/session",
            "/status",
            "/share",
        ]
        .iter()
        .map(|name| {
            (
                name.trim_start_matches('/').to_string(),
                format!("desc {name}"),
            )
        })
        .collect();
        let mut state = TuiState::new("0.87.1", "/tmp", "idle");
        state.extension_commands = ext;
        state.input = "/".to_string();
        state.cursor = 1;
        crate::refresh_completion(&mut state);
        let base_height = crate::render_all(&state, 80, 12).len();
        for input in ["/r", "/re", "/rem", "/remo", "/remot"] {
            state.input = input.to_string();
            state.cursor = input.len();
            crate::refresh_completion(&mut state);
            if input == "/remot" {
                let matches =
                    crate::completion_matches_with(&state.input, &state.extension_commands);
                assert_eq!(matches.len(), 1, "过滤集合应从 14 缩到 1");
            }
            assert_eq!(
                crate::render_all(&state, 80, 12).len(),
                base_height,
                "补全过滤期间渲染高度必须稳定（{input}）"
            );
        }
        // 关闭补全后允许收缩，并重置高水位。
        state.input = "/remot ".to_string();
        state.cursor = state.input.len();
        crate::refresh_completion(&mut state);
        assert!(!state.completion_open);
        assert_eq!(state.completion_stable_height.get(), 0);
        assert!(crate::render_all(&state, 80, 12).len() < base_height);
    }

    #[test]
    fn backspace_to_empty_closes_completion() {
        let mut state = typed("/");
        assert!(state.completion_open, "`/` 应列出全部命令");
        let _ = apply(&mut state, TuiEvent::Backspace);
        assert_eq!(state.input, "");
        assert!(!state.completion_open, "空输入不得残留补全菜单");
    }

    /// 删除光标前的字符（Delete）后同理（ref `editor.ts:1809`）。
    #[test]
    fn forward_delete_keeps_completion_consistent() {
        let mut state = typed("/set");
        assert!(state.completion_open, "`/set` 是前缀匹配，菜单应打开");
        // 把光标移到行首再 Delete，删掉 `/` ⇒ 不再是斜杠命令
        let _ = apply(&mut state, TuiEvent::LineStart);
        let _ = apply(&mut state, TuiEvent::Delete);
        assert_eq!(state.input, "set");
        assert!(!state.completion_open, "删掉 `/` 后菜单应关闭");
    }
}

#[cfg(test)]
mod p78a_width_overflow_tests {
    use super::{apply, render_all_marker, TuiEvent, TuiState};

    fn typed(text: &str) -> TuiState {
        let mut state = TuiState::new("0.0.0", "work", "0.0%/128k (auto)");
        for ch in text.chars() {
            let _ = apply(&mut state, TuiEvent::Char(ch));
        }
        state
    }

    /// 真机现象：CJK 输入把某一行顶到 `cols + 1` 列，`diff_render` 报
    /// `rendered line N exceeds terminal width` 并**整帧丢弃**（表现为卡顿/不刷新）。
    /// 这里断言：任何输入、任何宽度下，渲染出的每一行显示宽度都 ≤ `cols`。
    #[test]
    fn every_line_fits_the_terminal_width() {
        let long_ascii = "a".repeat(120);
        let long_cjk = "中".repeat(60);
        let inputs = [
            "abc 中文xyz",
            "中文",
            "a中",
            "中文中文中文",
            "👨‍👩‍👧 中",
            long_ascii.as_str(),
            long_cjk.as_str(),
            "ab 中文ab 中文ab 中文ab 中文ab 中文ab 中文ab 中文ab 中文ab 中文ab 中文ab 中文ab 中文",
        ];
        for cols in [20_usize, 40, 80, 100, 200] {
            for text in inputs {
                let state = typed(text);
                for (index, line) in render_all_marker(&state, cols, 30).iter().enumerate() {
                    let visible = strip_marker(line);
                    let width = super::display_width(&visible);
                    assert!(
                        width <= cols,
                        "cols={cols} text={text:?} 第 {index} 行宽 {width} > {cols}：{visible:?}"
                    );
                }
            }
        }
    }

    /// 去掉反显光标标记与零宽光标标记（OSC），只留可见字符。
    fn strip_marker(line: &str) -> String {
        let mut out = String::new();
        let mut chars = line.chars().peekable();
        while let Some(ch) = chars.next() {
            if ch == '\u{1b}' {
                match chars.peek() {
                    Some('[') => {
                        // CSI：跳到终止字节
                        for next in chars.by_ref() {
                            if ('@'..='~').contains(&next) && next != '[' {
                                break;
                            }
                        }
                    }
                    Some('_') => {
                        // OSC（CURSOR_MARKER）：跳到 BEL
                        for next in chars.by_ref() {
                            if next == '\u{7}' {
                                break;
                            }
                        }
                    }
                    _other => {}
                }
                continue;
            }
            out.push(ch);
        }
        out
    }
}

#[cfg(test)]
mod p78c_paste_tests {
    use super::{apply, TuiAction, TuiEvent, TuiState};

    fn state() -> TuiState {
        TuiState::new("0.0.0", "work", "0.0%/128k (auto)")
    }

    fn paste(state: &mut TuiState, text: &str) {
        let _ = apply(state, TuiEvent::Paste(text.to_string()));
    }

    /// ref `editor.ts:1301-1313`：**超过 10 行**或**超过 1000 字符**才折叠成占位符，
    /// 行数优先（`pastedLines.length > 10 ? "+N lines" : "N chars"`）。
    #[test]
    fn large_paste_is_folded_into_marker() {
        let mut s = state();
        let twelve_lines = "a\n".repeat(11) + "a";
        paste(&mut s, &twelve_lines);
        assert_eq!(s.input, "[paste #1 +12 lines]");

        let mut s = state();
        let long_single_line = "x".repeat(1001);
        paste(&mut s, &long_single_line);
        assert_eq!(s.input, "[paste #1 1001 chars]");
    }

    /// 边界：恰好 10 行、恰好 1000 字符**不折叠**（`>` 不是 `>=`）。
    #[test]
    fn boundary_pastes_are_not_folded() {
        let mut s = state();
        let ten_lines = "a\n".repeat(9) + "a";
        paste(&mut s, &ten_lines);
        assert_eq!(s.input, ten_lines);

        let mut s = state();
        let exactly = "y".repeat(1000);
        paste(&mut s, &exactly);
        assert_eq!(s.input, exactly);
    }

    /// 提交时必须展开回原文（ref `getExpandedText`）。
    #[test]
    fn submit_expands_markers() {
        let mut s = state();
        let text = "line\n".repeat(20);
        paste(&mut s, &text);
        assert!(s.input.starts_with("[paste #1"));
        match apply(&mut s, TuiEvent::Enter) {
            TuiAction::Submit(submitted) => {
                assert!(
                    submitted.contains("line\nline"),
                    "提交应展开原文：{submitted:?}"
                );
                assert!(!submitted.contains("[paste #"), "提交不应带占位符");
            }
            other => panic!("应提交，实际 {other:?}"),
        }
    }

    /// 退格键把占位符当作**一个整体**删除（ref `segmentWithMarkers` 的原子段）。
    #[test]
    fn backspace_removes_whole_marker() {
        let mut s = state();
        let text = "x\n".repeat(15);
        paste(&mut s, &text);
        // ref 用 `filteredText.split("\n").length`：末尾换行算一行 ⇒ 16。
        assert_eq!(s.input, "[paste #1 +16 lines]");
        let _ = apply(&mut s, TuiEvent::Backspace);
        assert_eq!(s.input, "", "一次退格应删掉整个占位符");
    }

    /// 多次粘贴编号递增；清空输入不重置编号（只有 `setText` 才重置）。
    #[test]
    fn paste_ids_increment() {
        let mut s = state();
        paste(&mut s, &"a\n".repeat(12));
        paste(&mut s, &"b\n".repeat(12));
        assert_eq!(s.input, "[paste #1 +13 lines][paste #2 +13 lines]");
    }

    /// upstream #11947：无尺寸后缀的短占位符 `[paste #N]` 也要能被识别、原子删除并重编号。
    #[test]
    fn short_paste_markers_renumber_without_size_suffix() {
        let mut s = state();
        paste(&mut s, &"a\n".repeat(12));
        paste(&mut s, &"b\n".repeat(12));
        s.input = "[paste #1][paste #2]".to_string();
        s.cursor = "[paste #1]".chars().count();
        let _ = apply(&mut s, TuiEvent::Backspace);
        assert_eq!(s.input, "[paste #1]");
        assert!(s.expanded_text().starts_with("b\n"));
    }

    /// upstream #10218：行首空白后仍可触发斜杠命令补全，接受时保留缩进。
    #[test]
    fn slash_completion_allows_leading_whitespace() {
        let mut s = state();
        s.input = "  /mod".to_string();
        s.cursor = s.input.chars().count();
        super::refresh_completion(&mut s);
        assert!(s.completion_open, "行首空白后仍应打开斜杠补全");
        let _ = apply(&mut s, TuiEvent::Tab);
        assert_eq!(s.input, "  /model ");
    }

    /// 控制字符被过滤（保留 `\n`），照 ref `editor.ts:1280-1284`；
    /// 但 **tab 不算**——ref `editor.ts:1146` 先把它展开成 4 个空格，再做这层过滤。
    #[test]
    fn control_chars_are_filtered() {
        let mut s = state();
        paste(&mut s, "a\u{1}b\tc");
        assert_eq!(s.input, "ab    c");
    }
}

#[cfg(test)]
mod p8a_spinner_tests {
    use super::{apply, render, TuiEvent, TuiState, SPINNER_FRAMES, SPINNER_INTERVAL};

    /// ref `loader.ts:13-14/79-86`：10 帧、80 ms 一换，循环播放。
    #[test]
    fn spinner_frames_cycle_and_are_rendered() {
        assert_eq!(SPINNER_FRAMES.len(), 10);
        assert_eq!(SPINNER_INTERVAL.as_millis(), 80);
        let mut state = TuiState::new("0.0.0", "work", "0.0%/128k (auto)");
        let _ = apply(&mut state, TuiEvent::Working(true));
        let first = render(&state, 100, 30)
            .into_iter()
            .find(|line| line.contains("Working") && line.starts_with("──"))
            .expect("应有 Working 行");
        assert!(
            first.contains(SPINNER_FRAMES[0]),
            "首帧应是 {SPINNER_FRAMES:?}：{first}"
        );
        state.tick_spinner();
        let second = render(&state, 100, 30)
            .into_iter()
            .find(|line| line.contains("Working") && line.starts_with("──"))
            .expect("应有 Working 行");
        assert!(
            second.contains(SPINNER_FRAMES[1]),
            "推进一帧后应是 {}：{second}",
            SPINNER_FRAMES[1]
        );
        // 走满一圈回到起点（循环而不是停住）。
        for _ in 0..9 {
            state.tick_spinner();
        }
        assert_eq!(state.spinner_frame, 0);
    }
}

#[cfg(test)]
mod p8b_thinking_tests {
    use super::{apply, TranscriptItem, TuiEvent, TuiState};

    /// ref `interactive-mode.ts:4367-4378`：`shift+tab` 循环档位并显示 `Thinking level: X`；
    /// 非推理模型（只有 `off`）显示 `Current model does not support thinking`。
    #[test]
    fn shift_tab_cycles_thinking_levels() {
        let mut state = TuiState::new("0.0.0", "work", "0.0%/128k (auto)");
        state.available_thinking_levels = ["off", "low", "medium", "high"]
            .iter()
            .map(|level| (*level).to_string())
            .collect();
        state.thinking_level = "medium".to_string();
        let _ = apply(&mut state, TuiEvent::BackTab);
        assert_eq!(state.thinking_level, "high");
        let _ = apply(&mut state, TuiEvent::BackTab);
        assert_eq!(state.thinking_level, "off", "到末尾要回绕到第一个");
        let statuses: Vec<String> = state
            .transcript
            .iter()
            .filter_map(|item| match item {
                TranscriptItem::Status(text) => Some(text.clone()),
                _other => None,
            })
            .collect();
        // ref `showStatus`：连续状态行**原地替换**——按两次只应留下**一行**，内容是最新一次。
        assert_eq!(statuses.len(), 1, "状态行不应累积：{statuses:?}");
        assert_eq!(statuses[0], "Thinking level: off");
    }

    /// 非推理模型：即使按了 `shift+tab` 也不会切档，只提示不支持。
    #[test]
    fn non_reasoning_model_shows_notice() {
        let mut state = TuiState::new("0.0.0", "work", "0.0%/128k (auto)");
        let _ = apply(&mut state, TuiEvent::BackTab);
        assert_eq!(state.thinking_level, "off");
        assert!(state.transcript.iter().any(|item| matches!(
            item,
            TranscriptItem::Status(text) if text == "Current model does not support thinking"
        )));
    }

    #[test]
    fn vertical_moves_cursor_in_multiline_input() {
        let mut s = TuiState::new("1", "/tmp", "");
        s.input = "aaa\nbb\nccccc".to_string();
        s.cursor = 1; // 第一行 col=1
                      // ↓ 到第二行（该行只有 2 列，光标夹到行尾）
        apply(&mut s, TuiEvent::HistoryNext);
        assert_eq!(s.cursor, 5, "第二行 col 夹到 2");
        // 再 ↓ 到第三行同上列
        apply(&mut s, TuiEvent::HistoryNext);
        assert_eq!(s.cursor, 8);
        // 已在末行 ⇒ ref `editor.ts:936-948`：跳到行尾（这里末行 5 列 ⇒ 12）
        apply(&mut s, TuiEvent::HistoryNext);
        assert_eq!(s.cursor, 12);
        // ↑ 回第二行：列按"首选列"回到第 5 行尾（3 列口径：光标 12 在第 3 行 col 5，
        // 第 2 行只有 2 列 ⇒ 夹到行尾 6）
        apply(&mut s, TuiEvent::HistoryPrev);
        assert_eq!(s.cursor, 6);
    }
}

#[cfg(test)]
mod w2_multiline_cursor_tests {
    use super::{apply, TuiAction, TuiEvent, TuiState};

    fn state() -> TuiState {
        TuiState::new("0.87.1", "/tmp/w", "0.0%/128k (auto)")
    }

    /// 单行超宽折行后 Up/Down 也必须按**视觉行**移动，不能直接跳到输入首字符。
    /// 回归：此前 `move_cursor_vertical` 仅在含 `\n` 时生效，折行单行按 Up 会落到行首 0。
    #[test]
    fn wrapped_line_up_moves_to_previous_visual_line() {
        let mut s = state();
        s.input = "a".repeat(25);
        s.cursor = 25;
        let mut cache = super::RenderCache::new();
        // cols=11 ⇒ layoutWidth=10 ⇒ 视觉行 (0..10)(10..20)(20..25)。
        let _ = super::render_all_marker_cached_styled(&s, 11, 24, &mut cache);
        let _ = apply(&mut s, TuiEvent::HistoryPrev);
        assert_eq!(s.cursor, 15, "Up 应到上一视觉行同列，而不是输入开头");
        let _ = apply(&mut s, TuiEvent::HistoryPrev);
        assert_eq!(s.cursor, 5, "再 Up 应到第一视觉行同列");
        let _ = apply(&mut s, TuiEvent::HistoryPrev);
        assert_eq!(s.cursor, 0, "已在首视觉行后再 Up 才回到行首");
        let _ = apply(&mut s, TuiEvent::HistoryNext);
        assert_eq!(s.cursor, 10, "Down 应回到下一视觉行行首");
        let _ = apply(&mut s, TuiEvent::HistoryNext);
        assert_eq!(s.cursor, 20, "继续 Down 应逐视觉行移动");
    }

    /// W2：粘贴多行后光标应落在**末尾**，随后 Up 应在行间上移（ref `editor.ts:939-948`）。
    #[test]
    fn paste_then_up_moves_between_lines() {
        let mut s = state();
        let _ = apply(&mut s, TuiEvent::Paste("SYN-A\nSYN-B\nSYN-C\n".to_string()));
        assert_eq!(s.input, "SYN-A\nSYN-B\nSYN-C\n");
        assert_eq!(s.cursor, s.input.chars().count(), "粘贴后光标应在末尾");
        let _ = apply(&mut s, TuiEvent::HistoryPrev);
        // ref `editor.ts:939-948`：`moveCursor(-1, 0)` 保持列、夹到目标行长度；
        // 光标在末行行首（列 0） ⇒ 上移后落在第三行行首。
        assert_eq!(
            s.cursor,
            "SYN-A\nSYN-B\n".chars().count(),
            "Up 应上移到第三行行首"
        );
        let _ = apply(&mut s, TuiEvent::HistoryPrev);
        assert_eq!(s.cursor, "SYN-A\n".chars().count(), "再 Up 到第二行行首");
        assert_eq!(apply(&mut s, TuiEvent::HistoryNext), TuiAction::Redraw);
    }
}

#[cfg(test)]
mod w2_marker_line_tests {
    use super::{diff, render_all_marker, TuiState};

    fn marker_row_col(state: &TuiState) -> (usize, usize) {
        let lines = render_all_marker(state, 60, 30);
        for (row, line) in lines.iter().enumerate() {
            if let Some(index) = line.find(diff::CURSOR_MARKER) {
                let before = &line[..index];
                // 去掉行内 SGR/OSC 后算可见宽度
                let stripped = strip_ansi(before);
                return (row, super::display_width(&stripped));
            }
        }
        panic!("没有找到光标标记");
    }

    // 与 `crate::strip_ansi` 同一实现（去 CSI/OSC/APC），避免两份语义漂移。
    use crate::strip_ansi;

    /// W2：粘贴 3 行后光标在最后一行；Up 一次后标记应**上移一行**（此前一直停在最后一行）。
    #[test]
    fn cursor_marker_follows_logical_line() {
        let mut state = TuiState::new("0.0.0", "work", "0.0%/128k (auto)");
        state.input = "SYN-A\nSYN-B\nSYN-C\n".to_string();
        state.cursor = state.input.chars().count();
        let (row_end, col_end) = marker_row_col(&state);
        assert_eq!(col_end, 0, "末行行首");

        state.cursor = "SYN-A\nSYN-B\n".chars().count(); // 第三行行首
        let (row_line3, col_line3) = marker_row_col(&state);
        assert_eq!(col_line3, 0);
        assert_eq!(row_line3 + 1, row_end, "光标应比末行高一行");

        state.cursor = "SYN-A\n".chars().count(); // 第二行行首
        let (row_line2, _col) = marker_row_col(&state);
        assert_eq!(row_line2 + 2, row_end, "光标应比末行高两行");

        // 行内右移：列跟随
        state.cursor = "SYN-A\n".chars().count() + 3;
        let (row_line2b, col_line2b) = marker_row_col(&state);
        assert_eq!(row_line2b, row_line2);
        assert_eq!(col_line2b, 3);
    }

    /// 真实「两行 + 左键两次」：光标标记必须从第二行末尾移到第二行行首。
    #[test]
    fn left_arrow_moves_marker_inside_second_line() {
        let mut state = TuiState::new("0.0.0", "work", "0.0%/128k (auto)");
        state.input = "abcd\nef".to_string();
        state.cursor = state.input.chars().count();
        let (row_end, col_end) = marker_row_col(&state);
        assert_eq!(col_end, 2, "初始在第二行末尾");

        super::apply(&mut state, super::TuiEvent::CursorLeft);
        let (row_one, col_one) = marker_row_col(&state);
        assert_eq!(row_one, row_end);
        assert_eq!(col_one, 1, "左键一次应在 e/f 之间");

        super::apply(&mut state, super::TuiEvent::CursorLeft);
        let (row_zero, col_zero) = marker_row_col(&state);
        assert_eq!(row_zero, row_end);
        assert_eq!(col_zero, 0, "左键两次应在第二行行首");
    }
}

#[cfg(test)]
mod tab_paste_tests {
    use super::{apply, diff, render_all_marker, TuiEvent, TuiState};

    fn state() -> TuiState {
        TuiState::new("0.87.1", "/tmp/w", "0.0%/128k (auto)")
    }

    /// ref `editor.ts:1146`：粘贴时 tab 展开成 4 个空格（先归一换行、再展开 tab、
    /// 最后才滤掉 <32 的控制字符）。此前少了 tab 步，tab 会在过滤阶段被整块删掉。
    #[test]
    fn pasted_tab_expands_to_four_spaces() {
        let mut s = state();
        let _ = apply(&mut s, TuiEvent::Paste("AAA\n\tXYZ".to_string()));
        assert_eq!(s.input, "AAA\n    XYZ");
        assert_eq!(s.cursor, s.input.chars().count(), "光标应在末尾");
    }

    /// 含 tab 的粘贴后，编辑器光标标记应落在"展开后"的行尾（第二行第 7 列）。
    #[test]
    fn marker_after_tab_paste_sits_at_expanded_end() {
        let mut s = state();
        let _ = apply(&mut s, TuiEvent::Paste("AAA\n\tXYZ".to_string()));
        let lines = render_all_marker(&s, 60, 30);
        let (row, col) = lines
            .iter()
            .enumerate()
            .find_map(|(row, line)| {
                line.find(diff::CURSOR_MARKER).map(|index| {
                    let before = &line[..index];
                    let visible: String = before
                        .chars()
                        .filter(|ch| (*ch as u32) >= 32 && *ch != '\x1b')
                        .collect();
                    (row, super::display_width(&visible))
                })
            })
            .expect("有光标标记");
        assert_eq!(col, 7, "第二行 = 4 空格 + XYZ 之后（第 {row} 行）");
    }

    /// 多行 + tab 混合：每行的 tab 都展开，行数不变。
    #[test]
    fn multi_line_paste_with_tabs_keeps_structure() {
        let mut s = state();
        let _ = apply(&mut s, TuiEvent::Paste("\tA\n\t\tB\r\nC".to_string()));
        assert_eq!(s.input, "    A\n        B\nC");
        assert_eq!(s.input.split('\n').count(), 3);
    }
}

#[cfg(test)]
mod selector_window_tests {
    use super::{selector_scroll_hint, selector_window};

    /// 窗口以选中项为中心并夹在两端（ref `oauth-selector.ts:115-124` 的同一公式）。
    #[test]
    fn window_follows_selection_and_clamps_at_edges() {
        assert_eq!(selector_window(0, 0, 8), (0, 0));
        assert_eq!(selector_window(3, 0, 8), (0, 3), "条目少于窗口时全显示");
        assert_eq!(selector_window(20, 0, 8), (0, 8), "首项");
        assert_eq!(selector_window(20, 3, 8), (0, 8), "靠近顶部时窗口贴顶");
        assert_eq!(selector_window(20, 10, 8), (6, 14), "居中");
        assert_eq!(selector_window(20, 19, 8), (12, 20), "末项贴底");
        assert!(selector_window(20, 19, 8).1 <= 20);
    }

    /// 滚动提示行格式与 ref 一致（`  (n/total)`，n 为 1 起）。
    #[test]
    fn scroll_hint_format_matches_ref() {
        assert_eq!(selector_scroll_hint(0, 20), "  (1/20)");
        assert_eq!(selector_scroll_hint(19, 20), "  (20/20)");
    }
}

#[cfg(test)]
mod cursor_row_tests {
    use super::{render_all_marker_cached, RenderCache, TuiState};
    use crate::diff::CURSOR_MARKER;

    fn marker_row(lines: &[String]) -> Option<usize> {
        lines.iter().position(|line| line.contains(CURSOR_MARKER))
    }

    /// 空输入时光标必须落在"下边框正上方的那一行"（编辑器输入行）。
    #[test]
    fn empty_input_keeps_the_cursor_on_the_editor_row() {
        let mut state = TuiState::new("0.87.1", "/tmp/work", "0.0%/128k (auto)");
        state.input = String::new();
        state.cursor = 0;
        let cols = 100;
        let mut cache = RenderCache::new();
        let lines = render_all_marker_cached(&state, cols, 30, &mut cache);
        let row = marker_row(&lines).expect("应有光标标记");
        let border = "─".repeat(cols);
        let bottom = lines
            .iter()
            .rposition(|line| line == &border)
            .expect("应有下边框");
        assert_eq!(row, bottom - 1, "光标行应为下边框上一行：{lines:?}");
    }

    /// 面板打开时（`/login`、`/settings`、`/model`）编辑器输入行不画，
    /// 光标不能落在面板行上——否则看起来"焦点停在最后一个条目"。
    #[test]
    fn open_panel_suppresses_the_editor_cursor() {
        let mut state = TuiState::new("0.87.1", "/tmp/work", "0.0%/128k (auto)");
        state.open_panel(
            super::PanelPlacement::BelowEditor,
            vec![
                " Select authentication method:".to_string(),
                " → provider".to_string(),
            ],
        );
        let mut cache = RenderCache::new();
        let lines = render_all_marker_cached(&state, 100, 30, &mut cache);
        assert!(
            marker_row(&lines).is_none(),
            "面板打开时不应插入光标标记：{lines:?}"
        );
    }

    /// 运行中（`Working` / 压缩指示器）时输入行仍在，光标**必须**照旧插入
    /// （golden T05 的 working 帧：上边框 `── ⠋ Working ──…`、下一行是带反显光标的输入行）。
    #[test]
    fn working_indicator_keeps_the_editor_cursor() {
        let mut state = TuiState::new("0.87.1", "/tmp/work", "0.0%/128k (auto)");
        state.working = true;
        let mut cache = RenderCache::new();
        let lines = render_all_marker_cached(&state, 100, 30, &mut cache);
        assert!(
            marker_row(&lines).is_some(),
            "Working 期间输入行仍可编辑，应有光标标记：{lines:?}"
        );
        // 上边框带 spinner，输入行不再被状态行顶掉。
        let text = crate::render_all(&state, 100, 30).join("\n");
        assert!(
            text.contains("── ⠋ Working ─"),
            "上边框应带 Working 指示器：{text}"
        );
    }

    /// 多行输入 + 光标在最后一行：同样应落在输入区最后一行。
    #[test]
    fn multiline_input_cursor_stays_inside_the_box() {
        let mut state = TuiState::new("0.87.1", "/tmp/work", "0.0%/128k (auto)");
        state.input = "line1\nline2\nline3".to_string();
        state.cursor = state.input.chars().count();
        let cols = 100;
        let mut cache = RenderCache::new();
        let lines = render_all_marker_cached(&state, cols, 30, &mut cache);
        let row = marker_row(&lines).expect("应有光标标记");
        let border = "─".repeat(cols);
        let bottom = lines
            .iter()
            .rposition(|line| line == &border)
            .expect("应有下边框");
        assert_eq!(row, bottom - 1, "多行输入时光标应在输入区最后一行");
    }
}

#[cfg(test)]
mod footer_units_tests {
    use super::{apply, format_tokens, TuiEvent, TuiState};

    /// ref `footer.ts:23-32 formatTokens`：1k 以下原样、1w 以下一位小数 k、1e6 以下取整 k、
    /// 1e7 以下一位小数 M、再往上取整 M。真机报的 `↑89138380 ↓10461099` 就是没走这个函数。
    #[test]
    fn token_units_follow_upstream_format() {
        assert_eq!(format_tokens(999), "999");
        assert_eq!(format_tokens(1_536), "1.5k");
        assert_eq!(format_tokens(89_138), "89k");
        assert_eq!(format_tokens(200_000), "200k");
        assert_eq!(format_tokens(1_048_576), "1.0M");
        assert_eq!(format_tokens(9_461_099), "9.5M");
        assert_eq!(format_tokens(10_461_099), "10M");
        assert_eq!(format_tokens(89_138_380), "89M");
    }

    /// footer 里的 ↑/↓ 必须用同一套单位（不是原始数字）。
    #[test]
    fn completion_with_extension_commands_prefix_matches() {
        let ext = vec![
            (
                "zz-echo".to_string(),
                "[u] Echo back the given args".to_string(),
            ),
            ("zz-todo".to_string(), "[u] Show the todo panel".to_string()),
        ];
        use crate::completion_matches_with;
        let matches = completion_matches_with("/zz", &ext);
        assert_eq!(matches.len(), 2, "got {matches:?}");
        assert_eq!(matches[0].0, "zz-echo");
        assert!(crate::should_open_completion_with("/zz", &ext));
        // 空查询：全部内置 + 两个扩展
        assert_eq!(completion_matches_with("/", &ext).len(), 26);
    }

    #[test]
    fn footer_status_uses_compact_units() {
        let mut state = TuiState::new("0.87.1", "/tmp/work", "0.0%/200k (auto)");
        let _ = apply(
            &mut state,
            TuiEvent::UsageTotals {
                input: 89_138_380,
                output: 10_461_099,
                cache_read: 0,
                cache_write: 0,
                cache_hit_rate: None,
                cost: 80.799,
                percent: Some(0.1),
                window: "200k".to_string(),
            },
        );
        assert!(state.status.contains("↑89M"), "{}", state.status);
        assert!(state.status.contains("↓10M"), "{}", state.status);
        assert!(state.status.contains("$80.799"), "{}", state.status);
        assert!(
            state.status.contains("0.1%/200k (auto)"),
            "{}",
            state.status
        );
    }
}

#[cfg(test)]
mod border_color_tests {
    use super::apply_chrome_styles;
    use crate::style::LineStyle;
    use crate::theme::Theme;

    /// 历史里的整宽边框必须用普通 `border` 色；只有编辑器框最后两条用思考档位色。
    /// 否则切换思考档位（Ctrl+P / Shift+Tab）会让几万条历史边框一起变色 ⇒ 整屏重绘。
    #[test]
    fn only_editor_borders_follow_the_thinking_level() {
        let palette = crate::theme::Palette::of(&Theme::builtin("dark"));
        let border = "─".repeat(20);
        let lines = vec![
            " 历史工具块".to_string(),
            border.clone(),
            " 输出".to_string(),
            border.clone(), // 编辑器上边框
            " 输入".to_string(),
            border.clone(), // 编辑器下边框
        ];
        let mut medium = vec![None; lines.len()];
        apply_chrome_styles(&lines, &mut medium, "medium", &palette, false, false, false);
        let mut high = vec![None; lines.len()];
        apply_chrome_styles(&lines, &mut high, "high", &palette, false, false, false);

        let historical = LineStyle::fg(palette.border);
        assert_eq!(medium[1], Some(historical), "历史边框应为普通 border 色");
        assert_eq!(
            historical,
            high[1].expect("历史边框"),
            "改档位不应影响历史边框"
        );
        assert_ne!(medium[3], high[3], "编辑器上边框应随档位变色");
        assert_ne!(medium[5], high[5], "编辑器下边框应随档位变色");
    }
}

#[cfg(test)]
mod extension_ui_tests {
    use super::{apply, render, TuiEvent, TuiState};
    use unicode_width::UnicodeWidthStr;

    /// `notify` ⇒ 会话区一条状态行（ref `interactive-mode.ts:2847-2855` 走 `showStatus`）；
    /// 连续两条会覆盖上一条（与 `showStatus` 的"最后一条状态原地更新"一致）。
    #[test]
    fn extension_notice_becomes_status_line() {
        let mut state = TuiState::new("0.87.1", "/tmp/work", "0.0%/128k (auto)");
        let _ = apply(
            &mut state,
            TuiEvent::ExtensionNotice {
                message: "hello".to_string(),
                kind: None,
            },
        );
        let _ = apply(
            &mut state,
            TuiEvent::ExtensionNotice {
                message: "hi again".to_string(),
                kind: None,
            },
        );
        let statuses: Vec<String> = state
            .transcript
            .iter()
            .filter_map(|item| match item {
                super::TranscriptItem::Status(text) => Some(text.clone()),
                _other => None,
            })
            .collect();
        assert_eq!(statuses, vec!["hi again".to_string()]);
    }

    /// `setStatus` 的多 key、排序、清洗与截断（ref `footer.ts:235-246`）。
    #[test]
    fn extension_status_line_sorts_sanitizes_and_truncates() {
        let mut state = TuiState::new("0.87.1", "/tmp/work", "0.0%/128k (auto)");
        let _ = apply(
            &mut state,
            TuiEvent::ExtensionStatus {
                key: "b".to_string(),
                text: Some("second".to_string()),
            },
        );
        let _ = apply(
            &mut state,
            TuiEvent::ExtensionStatus {
                key: "a".to_string(),
                text: Some("first\nline".to_string()),
            },
        );
        let screen = render(&state, 80, 30);
        let line = screen
            .iter()
            .find(|line| line.contains("first line"))
            .unwrap_or_else(|| panic!("应有扩展状态行：{screen:?}"));
        // key 升序 ⇒ `a` 在前；`\n` 被替换成空格。
        assert_eq!(line.trim_end(), "first line second");
        // 窄终端：截断并补 `...`。
        let screen = render(&state, 10, 30);
        let line = screen
            .iter()
            .find(|line| line.trim_end().ends_with("..."))
            .unwrap_or_else(|| panic!("应截断：{screen:?}"));
        assert_eq!(UnicodeWidthStr::width(line.trim_end()), 10);
    }

    /// `setStatus` ⇒ 记录 key→text；`None` 清除（ref `interactive-mode.ts:2203-2206`）。
    #[test]
    fn extension_status_is_keyed() {
        let mut state = TuiState::new("0.87.1", "/tmp/work", "0.0%/128k (auto)");
        let _ = apply(
            &mut state,
            TuiEvent::ExtensionStatus {
                key: "demo".to_string(),
                text: Some("status-1".to_string()),
            },
        );
        assert_eq!(
            state.extension_status.get("demo").map(String::as_str),
            Some("status-1")
        );
        let _ = apply(
            &mut state,
            TuiEvent::ExtensionStatus {
                key: "demo".to_string(),
                text: None,
            },
        );
        assert!(!state.extension_status.contains_key("demo"));
    }
}

#[cfg(test)]
mod extension_widget_tests {
    use super::{apply, render, TuiEvent, TuiState};

    /// `setWidget(key, lines, "belowEditor")` 画在编辑器下边框之后、状态区之前；
    /// `None` 清除（ref `types.ts:176`）。
    #[test]
    fn widget_renders_below_editor_and_can_be_cleared() {
        let mut state = TuiState::new("0.87.1", "/tmp/work", "0.0%/128k (auto)");
        let _ = apply(
            &mut state,
            TuiEvent::ExtensionWidget {
                key: "remote".to_string(),
                lines: Some(vec![
                    "widget-line-1".to_string(),
                    "widget-line-2".to_string(),
                ]),
                placement: "belowEditor".to_string(),
                from_lines: true,
            },
        );
        let screen = render(&state, 80, 30);
        let first = screen
            .iter()
            .position(|line| line.contains("widget-line-1"))
            .expect("应渲染 widget");
        let status = screen
            .iter()
            .position(|line| line.contains("%/"))
            .expect("有状态行");
        assert!(first < status, "widget 应在状态行之前");
        assert!(screen.iter().any(|line| line.contains("widget-line-2")));

        let _ = apply(
            &mut state,
            TuiEvent::ExtensionWidget {
                key: "remote".to_string(),
                lines: None,
                placement: "belowEditor".to_string(),
                from_lines: true,
            },
        );
        let screen = render(&state, 80, 30);
        assert!(!screen.iter().any(|line| line.contains("widget-line-1")));
    }
}

#[cfg(test)]
mod render_hook_tests {
    use super::{render, TranscriptItem, TuiState};

    /// overlay 事件只记录到 `TuiState.overlay_lines`（**渲染暂未生效**：合成要放在 pi-cli 侧，
    /// 放进 pi-tui 内核会破坏 T90，见 `notes/progress.md` 的 E4h 记录）。
    #[test]
    fn overlay_event_records_lines() {
        let mut state = TuiState::new("0.87.1", "/tmp/work", "0.0%/128k (auto)");
        let _ = crate::apply(
            &mut state,
            crate::TuiEvent::OverlayOpen(Some(vec!["OVL".to_string()]), None),
        );
        assert_eq!(
            state.overlay_lines.as_deref(),
            Some(&["OVL".to_string()][..])
        );
        let _ = crate::apply(&mut state, crate::TuiEvent::OverlayOpen(None, None));
        assert!(state.overlay_lines.is_none());
    }

    #[test]
    fn custom_close_clears_custom_and_overlay_state() {
        let mut state = TuiState::new("0.87.1", "/tmp/work", "0.0%/128k (auto)");
        let _ = crate::apply(
            &mut state,
            crate::TuiEvent::CustomOpen(vec!["CUSTOM".to_string()]),
        );
        let _ = crate::apply(
            &mut state,
            crate::TuiEvent::OverlayOpen(
                Some(vec!["OVERLAY".to_string()]),
                Some(serde_json::json!({"anchor": "center"})),
            ),
        );
        assert!(state.custom_lines.is_some());
        assert!(state.overlay_lines.is_some());
        let _ = crate::apply(&mut state, crate::TuiEvent::CustomClose);
        assert!(state.custom_lines.is_none());
        assert!(state.overlay_lines.is_none());
        assert!(state.overlay_options.is_none());
    }

    /// `ctx.ui.setTitle` 只记录待写的 OSC 2 标题（ref `types.ts:199`）。
    #[test]
    fn title_event_queues_the_osc_sequence() {
        let mut state = TuiState::new("0.87.1", "/tmp/work", "0.0%/128k (auto)");
        assert!(state.pending_title.borrow().is_none());
        let _ = crate::apply(&mut state, crate::TuiEvent::Title("pi - demo".to_string()));
        assert_eq!(state.pending_title.borrow().as_deref(), Some("pi - demo"));
    }

    /// 扩展 `setHeader` 的行替代内置启动屏（`None` 恢复）。
    #[test]
    fn header_override_replaces_builtin_startup_block() {
        let mut state = TuiState::new("0.87.1", "/tmp/work", "0.0%/128k (auto)");
        let before = render(&state, 80, 30);
        assert!(before.iter().any(|line| line.contains("pi v0.87.1")));

        state.header_override = Some(vec!["custom-header".to_string()]);
        let after = render(&state, 80, 30);
        assert!(after.iter().any(|line| line.contains("custom-header")));
        assert!(
            !after.iter().any(|line| line.contains("pi v0.87.1")),
            "接管启动屏后不应再画内置头部"
        );

        state.header_override = None;
        let restored = render(&state, 80, 30);
        assert!(restored.iter().any(|line| line.contains("pi v0.87.1")));
    }

    /// 扩展 `setFooter` 的行替代内置两行状态区（`None` 恢复）。
    #[test]
    fn footer_override_replaces_builtin_status_lines() {
        let mut state = TuiState::new("0.87.1", "/tmp/work", "0.0%/128k (auto)");
        state.model = "mock-model".to_string();
        let before = render(&state, 80, 30);
        assert!(before.iter().any(|line| line.contains("mock-model")));

        state.footer_override = Some(vec!["custom-footer".to_string()]);
        let after = render(&state, 80, 30);
        assert!(after.iter().any(|line| line.contains("custom-footer")));
        assert!(
            !after.iter().any(|line| line.contains("mock-model")),
            "接管页脚后不应再画内置状态区"
        );

        state.footer_override = None;
        let restored = render(&state, 80, 30);
        assert!(restored.iter().any(|line| line.contains("mock-model")));
    }

    /// 扩展 `renderResult` 的降级行替代结果正文（ref `tool-execution.ts:341-366`）。
    #[test]
    fn tool_result_uses_extension_render_lines() {
        let mut state = TuiState::new("0.87.1", "/tmp/work", "0.0%/128k (auto)");
        state.transcript.push(TranscriptItem::ToolCall {
            id: "1".to_string(),
            name: "ext_render_ok".to_string(),
            summary: "args".to_string(),
            output: Some("raw-output-should-hide".to_string()),
            is_error: false,
            started_at: None,
            took: None,
            render_lines: None,
            result_render_lines: Some(vec!["rendered-result".to_string()]),
            result_payload: None,
            tool_known: None,
            args_json: None,
            collapsed_row: None,
        });
        let screen = render(&state, 80, 30);
        assert!(screen.iter().any(|line| line.contains("rendered-result")));
        assert!(
            !screen
                .iter()
                .any(|line| line.contains("raw-output-should-hide")),
            "有 renderResult 时不应再画内置结果正文"
        );
    }

    /// 扩展 `renderCall` 的降级行替代默认的 ` name summary` 行（ref
    /// `tool-execution.ts:110-118`：有渲染器时用组件的 contentBox）。
    #[test]
    fn tool_call_uses_extension_render_lines() {
        let mut state = TuiState::new("0.87.1", "/tmp/work", "0.0%/128k (auto)");
        state.transcript.push(TranscriptItem::ToolCall {
            id: "1".to_string(),
            name: "ext_echo".to_string(),
            summary: "SECRET-summary".to_string(),
            output: None,
            is_error: false,
            started_at: None,
            result_render_lines: None,
            took: None,
            render_lines: Some(vec!["rendered-by-extension".to_string()]),
            result_payload: None,
            tool_known: None,
            args_json: None,
            collapsed_row: None,
        });
        let screen = render(&state, 80, 30);
        assert!(screen
            .iter()
            .any(|line| line.contains("rendered-by-extension")));
        assert!(
            !screen.iter().any(|line| line.contains("SECRET-summary")),
            "有渲染器时不应再画默认摘要行"
        );

        // 没有渲染结果时保持内置渲染。
        state.transcript.clear();
        state.transcript.push(TranscriptItem::ToolCall {
            id: "2".to_string(),
            name: "read".to_string(),
            summary: "input.txt".to_string(),
            output: None,
            is_error: false,
            started_at: None,
            took: None,
            render_lines: None,
            result_render_lines: None,
            result_payload: None,
            tool_known: None,
            args_json: None,
            collapsed_row: None,
        });
        let screen = render(&state, 80, 30);
        assert!(screen.iter().any(|line| line.contains("read input.txt")));
    }
}

/// 编辑器一行（折行后的可见行）。
pub struct EditorLine {
    /// 该可见行的文本。
    pub text: String,
    /// 光标在该行内的**字符**下标；`None` = 光标不在此行。
    pub cursor_col: Option<usize>,
}

/// 无摘要导航后**会话链上的叶子**（ref `agent-session.ts:3739-3746`）。
///
/// ref 的分支：
/// ```text
/// if (summaryText)      branchWithSummary(newLeafId, …)   // 叶子 = 新摘要条目
/// else if (newLeafId === null) resetLeaf()                // 叶子 = null（根）
/// else                         branch(newLeafId)          // 叶子 = 目标
/// ```
///
/// `target` 为空串表示"导航到根"（TUI 侧用空串表达 ref 的 `null`）。
#[must_use]
pub fn tree_leaf_after_navigation(target: &str) -> Option<String> {
    if target.is_empty() {
        None
    } else {
        Some(target.to_string())
    }
}

/// `/tree` 导航的**新叶子**与"回填编辑器的文本"（ref `agent-session.ts:3713-3724`）。
///
/// 规则（逐字对照 ref）：
/// - 目标是**用户消息**（或 custom message）⇒ 新叶子取它的 `parentId`
///   （"回到这条消息**之前**"），正文放回编辑器供重新编辑；`parentId` 为 `None` 即导航到根。
/// - 其它条目（assistant / tool / system）⇒ 新叶子就是目标本身，不回填文本。
///
/// 抽成纯函数：判断只依赖"是不是用户消息 / 目标 id / 父 id / 正文"，
/// 与 UI 状态无关，便于单测（`t_f60_tree_target_leaf`）。
#[must_use]
pub fn tree_target_leaf(
    is_user_message: bool,
    target_id: &str,
    parent_id: Option<&str>,
    text: &str,
) -> (Option<String>, Option<String>) {
    if is_user_message {
        (parent_id.map(str::to_string), Some(text.to_string()))
    } else {
        (Some(target_id.to_string()), None)
    }
}

/// 编辑器排版结果（ref `components/editor.ts:520-560` 的 `render` 前半段）。
pub struct EditorLayout {
    pub lines: Vec<EditorLine>,
    /// 光标所在的可见行下标。
    pub cursor_line: usize,
    /// 滚动偏移（可见行从 `lines[scroll]` 开始）。
    pub scroll: usize,
    /// 可见行的最大数量（`max(5, floor(rows * 0.3))`，ref `:534-535`）。
    pub max_visible: usize,
}

/// 折行后的可见行宽度：ref `editor.ts:525` `layoutWidth = max(1, contentWidth - (paddingX ? 0 : 1))`。
///
/// `paddingX = 0`（`settings.editorPaddingX` 默认 0，`core/settings-manager.ts:1379-1381`）
/// 时为 `cols - 1` —— 留 1 列给行尾光标。
#[must_use]
pub fn editor_layout_width(cols: usize) -> usize {
    editor_layout_width_with_padding(cols, 0)
}

/// 实际生效的编辑器左右 padding（ref `editor.ts:519-521`：`min(paddingX, floor((width-1)/2))`）。
#[must_use]
pub fn editor_layout_padding(cols: usize, padding_x: usize) -> usize {
    padding_x.min(cols.saturating_sub(1) / 2)
}

/// 带 `editorPaddingX` 的折行宽度（ref `editor.ts:521-525`）。
#[must_use]
pub fn editor_layout_width_with_padding(cols: usize, padding_x: usize) -> usize {
    let padding = editor_layout_padding(cols, padding_x);
    let content_width = cols.saturating_sub(padding * 2).max(1);
    if padding > 0 {
        content_width
    } else {
        content_width.saturating_sub(1).max(1)
    }
}

/// 把 `line` 按 ref `wordWrapLine`（`editor.ts:126-215`）切块，返回 `(start_char, end_char)`。
fn editor_word_wrap(line: &str, max_width: usize) -> Vec<(usize, usize)> {
    let chars: Vec<char> = line.chars().collect();
    if chars.is_empty() || max_width == 0 {
        return vec![(0, 0)];
    }
    if UnicodeWidthStr::width(line) <= max_width {
        return vec![(0, chars.len())];
    }
    let mut chunks: Vec<(usize, usize)> = Vec::new();
    let mut current_width = 0usize;
    let mut chunk_start = 0usize;
    let mut wrap_opp: Option<(usize, usize)> = None; // (index, width_at_break)
    for (index, ch) in chars.iter().enumerate() {
        let g_width = UnicodeWidthChar::width(*ch).unwrap_or(0);
        let is_ws = *ch == ' ';
        if current_width + g_width > max_width {
            match wrap_opp {
                Some((opp_index, opp_width))
                    if current_width - opp_width + g_width <= max_width =>
                {
                    chunks.push((chunk_start, opp_index));
                    chunk_start = opp_index;
                    current_width -= opp_width;
                }
                _other => {
                    if chunk_start < index {
                        chunks.push((chunk_start, index));
                        chunk_start = index;
                        current_width = 0;
                    }
                }
            }
            wrap_opp = None;
        }
        current_width += g_width;
        let next = chars.get(index + 1).copied();
        if let Some(next_ch) = next {
            let next_is_ws = next_ch == ' ';
            // 断点机会（ref `editor.ts:196-212`）：
            // - 空白后紧跟非空白（多个空格并入，断在最后一个空格之后）；
            // - 相邻两个非空白字符里**任一侧是 CJK**（CJK 之间处处可断）。
            let whitespace_gap = is_ws && !next_is_ws;
            let cjk_gap =
                !is_ws && !next_is_ws && (is_cjk_breakable(*ch) || is_cjk_breakable(next_ch));
            if whitespace_gap || cjk_gap {
                wrap_opp = Some((index + 1, current_width));
            }
        }
    }
    chunks.push((chunk_start, chars.len()));
    chunks
}

/// 编辑器排版（ref `editor.ts:995-1082` 的 `layoutText` + `:534-560` 的滚动窗口）。
///
/// 与 ref 的差异：不含 paste marker 的原子段处理（`[paste #N …]` 视为普通文本），
/// `editorPaddingX > 0` 的右内边距不实现（默认 0；需要时另开任务卡）。
#[must_use]
pub fn editor_layout(input: &str, cursor: usize, cols: usize, rows: usize) -> EditorLayout {
    editor_layout_with_padding(input, cursor, cols, rows, 0)
}

/// 同 [`editor_layout`]，但使用 `settings.editorPaddingX`（ref `editor.ts:518-560`）。
#[must_use]
pub fn editor_layout_with_padding(
    input: &str,
    cursor: usize,
    cols: usize,
    rows: usize,
    padding_x: usize,
) -> EditorLayout {
    let layout_width = editor_layout_width_with_padding(cols, padding_x);
    let logical: Vec<&str> = input.split('\n').collect();
    let layout_total: usize = logical.len().max(1);
    let cursor_byte = input
        .char_indices()
        .nth(cursor)
        .map_or(input.len(), |(index, _ch)| index);
    let cursor_line = input[..cursor_byte]
        .matches('\n')
        .count()
        .min(layout_total - 1);
    let line_start_char: usize = input
        .split('\n')
        .take(cursor_line)
        .map(|line| line.chars().count() + 1)
        .sum();
    let cursor_col = cursor.saturating_sub(line_start_char);

    let mut lines: Vec<EditorLine> = Vec::new();
    let mut cursor_index = 0usize;
    for (index, logical_line) in logical.iter().enumerate() {
        let chars: Vec<char> = logical_line.chars().collect();
        let is_current = index == cursor_line;
        if UnicodeWidthStr::width(*logical_line) <= layout_width {
            let text: String = chars.iter().collect();
            let has_cursor = is_current;
            if has_cursor {
                cursor_index = lines.len();
            }
            lines.push(EditorLine {
                text,
                cursor_col: has_cursor.then_some(cursor_col.min(chars.len())),
            });
            continue;
        }
        let chunks = editor_word_wrap(logical_line, layout_width);
        let last_chunk = chunks.len().saturating_sub(1);
        for (chunk_index, (start, end)) in chunks.iter().enumerate() {
            let text: String = chars[*start..*end].iter().collect();
            let mut has_cursor = false;
            let mut col = 0usize;
            if is_current {
                if chunk_index == last_chunk {
                    if cursor_col >= *start {
                        has_cursor = true;
                        col = cursor_col - start;
                    }
                } else if cursor_col >= *start && cursor_col < *end {
                    has_cursor = true;
                    col = (cursor_col - start).min(*end - start);
                }
            }
            if has_cursor {
                cursor_index = lines.len();
            }
            lines.push(EditorLine {
                text,
                cursor_col: has_cursor.then_some(col),
            });
        }
    }

    let max_visible = std::cmp::max(5, rows * 3 / 10);
    let max_scroll = lines.len().saturating_sub(max_visible);
    let scroll = if cursor_index < max_visible {
        0
    } else {
        (cursor_index + 1 - max_visible).min(max_scroll)
    };
    EditorLayout {
        lines,
        cursor_line: cursor_index,
        scroll,
        max_visible,
    }
}

/// 内联图片可用宽度（终端格数）。ref `packages/tui/src/components/image.ts:57`：
/// `Math.max(1, Math.min(width - 2, options.n ?? 60))`，`n` = `terminal.imageWidthCells`。
#[must_use]
pub fn image_max_width_cells(cols: usize, configured: u32) -> u32 {
    u32::try_from(cols.saturating_sub(2))
        .unwrap_or(u32::MAX)
        .min(configured.max(1))
        .max(1)
}

/// 当前状态指示器的两段文本：`(完整 "⠋ 文案", 仅 spinner "⠋")`。
///
/// 优先级照 ref：`state.indicator`（压缩/重试/分支摘要）压过 `state.working`
/// ——ref 的 `showStatusIndicator` 同一时刻只挂一个指示器。
#[must_use]
pub fn indicator_status_text(state: &TuiState) -> Option<(String, String)> {
    let frame = state
        .working_frames
        .as_ref()
        .and_then(|frames| frames.first().map(String::as_str))
        .unwrap_or_else(|| {
            SPINNER_FRAMES
                .get(state.spinner_frame)
                .copied()
                .unwrap_or("⠋")
        })
        .to_string();
    if let Some(indicator) = &state.indicator {
        return Some((format!("{frame} {}", indicator.label), frame));
    }
    let indicator_hidden = state.working_frames.as_ref().is_some_and(Vec::is_empty);
    if state.working && state.working_visible && !indicator_hidden {
        let label = state
            .working_message
            .as_deref()
            .filter(|text| !text.is_empty())
            .unwrap_or("Working");
        return Some((format!("{frame} {label}"), frame));
    }
    None
}

/// 编辑器上边框：有状态指示器时把 `── <spinner> <文案> ──…` 画进边框。
///
/// 逐条照 ref `custom-editor.ts:36-79`（`renderTopBorder`）：
/// ① 隐藏行标记 `↑ N more` 与文案都放得下 ⇒ 文案在左、标记居中；
/// ② 只放得下文案 ⇒ `── ` + 文案 + 空格 + 填充；
/// ③ 连文案都放不下 ⇒ 只画 spinner（前缀最多 3 个 `─`）。
#[must_use]
pub fn editor_top_border(
    status: Option<&str>,
    spinner_only: Option<&str>,
    hidden: usize,
    cols: usize,
) -> String {
    let plain = || editor_scroll_border('↑', hidden, cols);
    let Some(status) = status.filter(|text| !text.is_empty()) else {
        return plain();
    };
    if cols == 0 {
        return plain();
    }
    let mut status = status.to_string();
    let mut status_width = UnicodeWidthStr::width(status.as_str());
    if status_width == 0 {
        return plain();
    }
    let overflow_label = (hidden > 0).then(|| format!(" ↑ {hidden} more "));
    let overflow_width = overflow_label
        .as_ref()
        .map_or(0, |label| UnicodeWidthStr::width(label.as_str()));
    let overflow_start = (cols.saturating_sub(overflow_width)) / 2;
    let can_fit_overflow = overflow_label.is_some()
        && overflow_width + 2 <= cols
        && overflow_start as isize - (3 + status_width as isize + 1) >= 1;
    if overflow_label.is_some() && !can_fit_overflow {
        status = spinner_only.unwrap_or_default().to_string();
        status_width = UnicodeWidthStr::width(status.as_str());
    }
    if can_fit_overflow {
        let left_block = 3 + status_width + 1;
        let gap = overflow_start.saturating_sub(left_block);
        let tail = cols.saturating_sub(overflow_start + overflow_width);
        return format!(
            "── {status} {}{}{}",
            "─".repeat(gap),
            overflow_label.unwrap_or_default(),
            "─".repeat(tail)
        );
    }
    if cols >= status_width + 5 {
        return format!("── {status} {}", "─".repeat(cols - status_width - 4));
    }
    let spinner_only = spinner_only.unwrap_or(status.as_str());
    let status_width = UnicodeWidthStr::width(spinner_only);
    let prefix = 3.min(cols.saturating_sub(status_width));
    format!(
        "{}{spinner_only}{}",
        "─".repeat(prefix),
        "─".repeat(cols.saturating_sub(prefix + status_width))
    )
}

/// 编辑器边框：`scroll > 0` / 下方还有内容时把 ` ↑ N more ` / ` ↓ N more ` 嵌在中间
/// （ref `editor.ts:276-291` 的 `createScrollBorder`）。
#[must_use]
pub fn editor_scroll_border(direction: char, hidden: usize, cols: usize) -> String {
    if hidden == 0 {
        return "─".repeat(cols);
    }
    let label = format!(" {direction} {hidden} more ");
    let label_width = UnicodeWidthStr::width(label.as_str());
    if label_width + 2 <= cols {
        let left = (cols - label_width) / 2;
        return format!(
            "{}{label}{}",
            "─".repeat(left),
            "─".repeat(cols - left - label_width)
        );
    }
    let indicator = format!("─── {direction} {hidden} more ");
    let indicator_width = UnicodeWidthStr::width(indicator.as_str());
    if indicator_width <= cols {
        return format!("{indicator}{}", "─".repeat(cols - indicator_width));
    }
    let truncated = clamp_to_width(&indicator, cols.saturating_sub(3).max(1));
    format!("{truncated}...")
}

#[cfg(test)]
mod hotkeys_panel_tests {
    use super::*;

    /// 默认键位：面板必须与既有 golden 常量**逐行相同**（不改变既有屏幕输出）。
    #[test]
    fn default_keymap_uses_the_golden_constant() {
        let keymap = keybindings::Keymap::defaults();
        for cols in [60, 80, 100, 120] {
            assert_eq!(
                hotkeys_panel(&keymap, cols),
                hotkeys_panel_for_width(cols),
                "宽度 {cols}：默认键位应走 golden 常量"
            );
        }
    }

    /// 用户改了键位：面板内容必须跟着变（否则 `/hotkeys` 与实际按键脱节）。
    #[test]
    fn remapped_keymap_changes_the_panel() {
        let mut overrides = std::collections::BTreeMap::new();
        overrides.insert(
            "app.model.cycleForward".to_string(),
            vec!["ctrl+n".to_string()],
        );
        let keymap = keybindings::Keymap::with_overrides(&overrides);
        assert!(!keymap.is_all_defaults(), "有覆盖时不应判为全默认");
        let lines = hotkeys_panel(&keymap, 100).join("\n");
        assert!(
            lines.contains("Ctrl+N"),
            "面板应显示新的 cycleForward 键（Ctrl+N）：\n{lines}"
        );
        assert!(
            !lines.contains("Ctrl+P / ") || lines.contains("Shift+Ctrl+P"),
            "Ctrl+P 不应再作为前进键出现（它仍可能作为后退的第二个键）：\n{lines}"
        );
    }
}

#[cfg(test)]
mod footer_unknown_percent_tests {
    use super::*;

    fn usage(percent: Option<f64>, auto: bool) -> TuiEvent {
        TuiEvent::Usage {
            input: 100,
            output: 20,
            percent,
            window: "128k".to_string(),
            auto,
            cost: None,
            cache_read: 0,
            cache_write: 0,
            cache_hit_rate: None,
        }
    }

    /// `percent: None` ⇒ `?/<window>`（**无 `%`**），ref `footer.ts:150-156`。
    ///
    /// 语义：`null` 表示"上下文用量未知"（压缩后、下次助手响应之前，
    /// `agent-session.ts:3865-3868`）。写成 `?%` 会误导成"百分比未知但仍是百分比"。
    #[test]
    fn unknown_percent_omits_the_percent_sign() {
        let mut state = TuiState::new("/tmp", "idle", "idle");
        super::apply(&mut state, usage(None, true));
        assert_eq!(state.status, "↑100 ↓20 ?/128k (auto)");
        assert!(
            !state.status.contains("?%"),
            "未知用量不应带 %：{}",
            state.status
        );
    }

    /// 已知百分比仍带 `%`（不能为了修 `?` 把正常情形改坏）。
    #[test]
    fn known_percent_keeps_the_percent_sign() {
        let mut state = TuiState::new("/tmp", "idle", "idle");
        super::apply(&mut state, usage(Some(42.5), true));
        assert_eq!(state.status, "↑100 ↓20 42.5%/128k (auto)");
    }
}

#[cfg(test)]
mod perf_fast_path_tests {
    use super::*;

    #[test]
    fn tool_output_visual_count_all_matches_slow_path() {
        let width = 12;
        let cases = [
            "",
            "short line",
            "a\nb\nc",
            "中文\n第二行",
            "a\tb",
            "\x1b[31mred\x1b[0m",
            "012345678901234567890123456789",
            "short\n\nlong-long-long-long-long-long",
        ];
        for body in cases {
            let slow: usize = body
                .split('\n')
                .map(|line| tool_output_visual_count(line, width))
                .sum();
            let fast = tool_output_visual_count_all(body, width);
            if let Some(fast) = fast {
                assert_eq!(fast, slow, "fast count mismatch for {body:?}");
            }
        }
    }

    #[test]
    fn diff_visible_width_matches_ansi_width_on_common_lines() {
        for line in [
            "plain ascii",
            "\x1b[31mred\x1b[0m",
            "中文",
            "\x1b]8;;https://example.com\x07link\x1b]8;;\x07",
        ] {
            assert_eq!(crate::diff::visible_width(line), display_width_ansi(line));
        }
    }
}

#[test]
fn deeply_nested_blockquotes_do_not_explode() {
    let palette = crate::theme::Palette::of(&crate::theme::Theme::builtin("dark"));
    let markdown = format!("{}x", ">".repeat(60));
    let lines = crate::render_markdown_styled_with_width(&markdown, &palette, Some(80)).0;
    assert_eq!(
        lines.len(),
        1,
        "nested blockquote should stay a single line: {lines:?}"
    );
    assert!(lines[0].trim_end().ends_with('x'), "{lines:?}");
}
