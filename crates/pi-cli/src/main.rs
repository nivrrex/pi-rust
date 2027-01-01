//! pi-cli：`pi-rs` 二进制入口。
//!
//! 规格来源：`ref/pi-0.87.1/packages/coding-agent/src/main.ts` 与 `cli/args.ts`，
//! 抽取结果见 `spec/i-cli.md`。
//!
//! **职责边界**：解析参数（`args.rs`，纯逻辑）、判定模式、准备运行期（`runtime.rs`）、
//! 跑 print 模式（`print_mode.rs`）。遇到不该继续的情况一律**明确报错退出**。
//!
//! 未识别的 `--flag` 交给扩展系统处理（与 TS 一致）；扩展未声明时与
//! 已识别但本实现未支持的 flag 一样**报错退出**，不静默忽略。

// 用**库**里的解析器，不要在 bin 里再声明一份 `mod args;`——两份会是不同的类型
// （`args::Args` 与 `pi_cli::args::Args`），编译器会以类型不匹配的形式指出这一点。
use pi_cli::args::{self, AppMode, Args};
use std::io::{IsTerminal, Read};
use std::process::ExitCode;
use std::sync::Arc;

/// 加载内置模型目录（P7-6am/M）。
///
/// ref 的目录存在 `<agentDir>/models-store.json`（`core/models-store.ts:46-60`，形状为
/// `{provider: {models:[…], checkedAt, etag}}`）；也兼容 oracle 导出的 `{provider:[…]}` 形状
/// （如 `pi-official-catalog.json`）。缺失或解析失败都**不致命**：退回"无目录"（即原来的行为）。
fn load_builtin_catalog(agent_dir: &std::path::Path) -> Option<Arc<pi_ai::config::BuiltInCatalog>> {
    // **必须走 `runtime::load_builtin_catalog`**：它先试编译期内嵌目录，再回落
    // `<agentDir>/models-store.json` / `pi-official-catalog.json`。
    // 此前这里只读文件、**不含内嵌目录** ⇒ 只放 `auth.json` 的机器（pi 盒子）上
    // 目录为空：`resolve_with_catalog` 报 "models.json 中没有名为 openrouter 的 provider"，
    // 交互模式还会因为"无模型"把 `/model` 退化成硬编码的 mock-model。
    pi_cli::runtime::load_builtin_catalog(agent_dir)
}

/// `-c`/`--resume` 的 cwd 过滤（ref `session-manager.ts:1791-1796`）：
/// 只有自定义会话目录才按 header `cwd` 过滤；默认分区目录里取最新一份，不看 header。
/// 显式 `--session <path>` 恢复时的工作目录：取会话头里的 `cwd`。
///
/// ref `core/session-manager.ts:1779`：`resume()` 用
/// `cwdOverride ?? header.cwd ?? process.cwd()`；而 `continueRecent()`（`-c`）用的是
/// **传入的进程 cwd**（`:1791-1800` 直接 `new SessionManager(cwd, …)`），两者不同，
/// 所以这里只处理显式路径。
///
/// 拿不到（没有 `--session`、旧会话没写 `cwd`、目录已不存在）时返回 `None`，
/// 调用方回落到进程 cwd。
fn resumed_session_cwd(
    parsed: &Args,
    _paths: &pi_cli::runtime::Paths,
    _cwd: &std::path::Path,
) -> Option<std::path::PathBuf> {
    let path = parsed.session.as_deref().map(std::path::PathBuf::from)?;
    let header = pi_core::session_io::SessionFile::read_header(&path).ok()?;
    let recorded = std::path::PathBuf::from(header.cwd?);
    recorded.is_dir().then_some(recorded)
}

/// 显式 `--session <path>` 的会话头 cwd 不存在时返回 (会话文件, 记录的 cwd)。
///
/// ref `core/session-cwd.ts:14-29`：`!sessionCwd || existsSync(sessionCwd)` 不算缺失；
/// 空 cwd 与不存在的目录才进入确认/报错分支。
fn missing_session_cwd_recorded(parsed: &Args) -> Option<(std::path::PathBuf, String)> {
    let path = parsed.session.as_deref().map(std::path::PathBuf::from)?;
    let header = pi_core::session_io::SessionFile::read_header(&path).ok()?;
    let recorded = header.cwd?;
    if recorded.is_empty() || std::path::Path::new(&recorded).is_dir() {
        return None;
    }
    Some((path, recorded))
}

/// 非交互模式（print/json/rpc）遇到会话头 cwd 不存在时的错误文案
/// （ref `session-cwd.ts:23-30` 的 `formatMissingSessionCwdError`）。
fn missing_session_cwd_error(parsed: &Args, fallback_cwd: &std::path::Path) -> Option<String> {
    let (path, recorded) = missing_session_cwd_recorded(parsed)?;
    Some(format!(
        "Stored session working directory does not exist: {recorded}\nSession file: {}\nCurrent working directory: {}",
        path.display(),
        fallback_cwd.display()
    ))
}

/// `--session` / `--fork` 的参数解析（ref `main.ts:251-279`）：
/// 含路径分隔符或 `.jsonl` 后缀按路径处理；否则按会话 id/前缀在当前项目与全局目录查找。
fn looks_like_session_path(arg: &str) -> bool {
    arg.contains('/') || arg.contains('\\') || arg.ends_with(".jsonl")
}

fn scan_session_dir(
    dir: &std::path::Path,
    arg: &str,
    filter_cwd: Option<&std::path::Path>,
) -> (Option<std::path::PathBuf>, Option<std::path::PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return (None, None);
    };
    let mut files: Vec<(std::time::SystemTime, std::path::PathBuf)> = entries
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == "jsonl") {
                let modified = std::fs::metadata(&path)
                    .ok()
                    .and_then(|meta| meta.modified().ok())
                    .unwrap_or(std::time::UNIX_EPOCH);
                Some((modified, path))
            } else {
                None
            }
        })
        .collect();
    files.sort_by_key(|(modified, _path)| std::cmp::Reverse(*modified));
    let want = filter_cwd
        .map(|cwd| pi_cli::session_writer::normalize_cwd_for_compare(&cwd.to_string_lossy()));
    let mut prefix_match = None;
    for (_modified, path) in files {
        let Ok(header) = pi_core::session_io::SessionFile::read_header(&path) else {
            continue;
        };
        if let (Some(want), Some(recorded)) = (&want, header.cwd.as_deref()) {
            if pi_cli::session_writer::normalize_cwd_for_compare(recorded) != *want {
                continue;
            }
        }
        if header.id == arg {
            return (Some(path), None);
        }
        if prefix_match.is_none() && header.id.starts_with(arg) {
            prefix_match = Some(path);
        }
    }
    (None, prefix_match)
}

fn resolve_session_argument(
    arg: &str,
    cwd: &std::path::Path,
    paths: &pi_cli::runtime::Paths,
) -> Result<std::path::PathBuf, String> {
    if looks_like_session_path(arg) {
        let path = std::path::PathBuf::from(arg);
        return Ok(if path.is_absolute() {
            path
        } else {
            cwd.join(path)
        });
    }
    let default_dir = pi_core::session_path::default_session_dir(
        &cwd.to_string_lossy(),
        &paths.agent_dir.to_string_lossy(),
    );
    let filter_cwd = (paths.session_dir != default_dir).then_some(cwd);
    let (exact, prefix) = scan_session_dir(&paths.session_dir, arg, filter_cwd);
    if let Some(path) = exact.or(prefix) {
        return Ok(path);
    }
    // 全局搜索：自定义 sessionDir 已按上游只在给定目录里查；默认目录则扫
    // `<agentDir>/sessions/*` 下所有项目目录。
    if paths.session_dir == default_dir {
        let root = paths.agent_dir.join("sessions");
        let mut global_prefix = None;
        if let Ok(entries) = std::fs::read_dir(&root) {
            for entry in entries.flatten() {
                let dir = entry.path();
                if !dir.is_dir() {
                    continue;
                }
                let (exact, prefix) = scan_session_dir(&dir, arg, None);
                if let Some(path) = exact {
                    return Ok(path);
                }
                if global_prefix.is_none() {
                    global_prefix = prefix;
                }
            }
        }
        if let Some(path) = global_prefix {
            return Ok(path);
        }
    }
    Err(format!("No session found matching '{arg}'"))
}

fn find_existing_local_session_id(
    id: &str,
    cwd: &std::path::Path,
    paths: &pi_cli::runtime::Paths,
) -> Option<std::path::PathBuf> {
    let default_dir = pi_core::session_path::default_session_dir(
        &cwd.to_string_lossy(),
        &paths.agent_dir.to_string_lossy(),
    );
    let filter_cwd = (paths.session_dir != default_dir).then_some(cwd);
    let (exact, _prefix) = scan_session_dir(&paths.session_dir, id, filter_cwd);
    exact
}

fn continue_cwd_filter<'a>(
    paths: &pi_cli::runtime::Paths,
    cwd: &'a std::path::Path,
) -> Option<&'a std::path::Path> {
    pi_cli::session_writer::should_filter_by_cwd(&paths.session_dir, cwd, &paths.agent_dir)
        .then_some(cwd)
}

/// 构建时刻（UTC，`YYYY-MM-DDTHH:MM:SSZ`）——由 `build.rs` 注入的 epoch 换算。
fn build_stamp() -> String {
    let epoch: u64 = env!("PI_BUILD_EPOCH").parse().unwrap_or(0);
    let days = epoch / 86_400;
    let seconds = epoch % 86_400;
    // 民用日期换算（Howard Hinnant 的 days-from-civil 逆算法），避免引入时间库。
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        seconds / 3600,
        (seconds % 3600) / 60,
        seconds % 60
    )
}

/// 退出前把扩展的会话 sink 排空并 join（F23/S3 的 R2）。
///
/// 用 `Drop` 覆盖所有退出路径（print/TUI/rpc/`--list-tools` 等），上限 2s：
/// sink 卡住或磁盘很慢时不拖死进程，只打一条告警。
struct SessionSinkFlush;

impl Drop for SessionSinkFlush {
    fn drop(&mut self) {
        pi_cli::ext_tools::shutdown_session_sink(std::time::Duration::from_secs(2));
    }
}

/// 把 `SIGPIPE` 复位成默认处置（进程被信号终止），而不是 Rust 运行时默认的"忽略"。
///
/// 为什么需要：Rust 默认把 `SIGPIPE` 设为 `SIG_IGN`，于是向已关闭的管道写入会返回
/// `EPIPE`，而 `println!` 会把它当致命错误 **panic**（`failed printing to stdout:
/// Broken pipe`）。`pi-rs --version | head -1` 这类最普通的用法都会踩到。
/// 复位后行为与普通 Unix 程序一致：进程被 `SIGPIPE` 终止（shell 看到退出码 141）。
#[cfg(unix)]
#[expect(
    unsafe_code,
    reason = "`signal(2)` 是进程级信号处置，std 无安全等价 API；只在本函数调用一次"
)]
fn restore_default_sigpipe() {
    // SAFETY: `libc::signal` 只接收信号编号与 `SIG_DFL` 这个常量处置值——
    // 没有注册任何函数指针、也不解引用任何指针；调用不依赖前置状态，
    // 失败时返回旧的处置值（`SIG_ERR`）而不是产生未定义行为。
    // lint-banned: allow-unsafe
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
}

#[cfg(not(unix))]
fn restore_default_sigpipe() {}

fn main() -> ExitCode {
    // 必须在任何输出之前：`--help`/`--version` 被 `head` 截断时不应 panic。
    restore_default_sigpipe();
    pi_cli::stages::mark("process_start");
    let _session_sink_flush = SessionSinkFlush;
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let mut parsed = args::parse(&argv);
    // `-e/--extension`：**任何** `default_tools`（含 `--list-tools`）之前登记。
    pi_cli::ext_tools::set_extra_extensions(&parsed.extension_paths);
    // `--no-extensions/-ne`：只跳过发现，`-e` 仍生效（ref `resource-loader.ts:452-454`）。
    pi_cli::ext_tools::set_no_extensions(parsed.no_extensions);
    // 未知 `--flag` 先暂存，等扩展 `registerFlag` 之后再校验（ref 两阶段解析）。
    pi_cli::ext_tools::set_unknown_flags(parsed.unknown_flags.clone());

    if !parsed.diagnostics.is_empty() {
        // ref `main.ts:608-616`：Error 与 Warning 都在 version/help 前打印；只有 Error 退出 1。
        for diagnostic in &parsed.diagnostics {
            let prefix = if diagnostic.is_error {
                "Error"
            } else {
                "Warning"
            };
            eprintln!("{prefix}: {}", diagnostic.message);
        }
        if parsed.has_errors() {
            return ExitCode::from(1);
        }
    }
    if parsed.version {
        println!("pi-rs {}", pi_core::VERSION);
        // P8d/B2：构建信息（提交号 + 构建时刻）。冒烟脚本用它确认"跑的是不是最新二进制"。
        println!("built {} commit {}", build_stamp(), env!("PI_BUILD_COMMIT"));
        return ExitCode::SUCCESS;
    }
    // `--export <session.jsonl> [output]`（ref `main.ts:624-635`）：
    // 读**任意**会话文件 → 导出 → 打 `Exported to: <path>` → 退出 0。
    // 与 `/export` 命令共用同一套导出实现；输出路径省略时用默认名。
    if let Some(source) = parsed.export.as_deref() {
        let target = parsed
            .messages
            .first()
            .map_or_else(std::path::PathBuf::new, std::path::PathBuf::from);
        match pi_cli::tui::export_branch_to_html(std::path::Path::new(source), &target) {
            Ok(path) => {
                println!("Exported to: {}", path.display());
                return ExitCode::SUCCESS;
            }
            Err(error) => {
                eprintln!("Error: {error}");
                return ExitCode::from(1);
            }
        }
    }
    // ref `main.ts:694-700`：`--name` trim 后为空即退出 1（在 `--help` 短路之前）。
    let session_name = match parsed.name.as_deref() {
        Some(raw) if raw.trim().is_empty() => {
            eprintln!("Error: --name requires a non-empty value");
            return ExitCode::from(1);
        }
        Some(raw) => Some(raw.trim().to_string()),
        None => None,
    };
    // ref `main.ts:619,624,857`：version、export 都在 `--help` 之前处理。
    if parsed.help {
        print_help();
        return ExitCode::SUCCESS;
    }
    // `--session-id <id>`（ref `main.ts:314-336` 的 `validateSessionIdFlags`）：
    // ① 与 `--session`/`--continue`/`--resume` **互斥**；② 校验字符集。
    // 此前这个 flag 被解析、但**从未被使用** ⇒ 仍生成随机 UUID，flag 形同虚设。
    if let Some(id) = parsed.session_id.as_deref() {
        let mut conflicts: Vec<&str> = Vec::new();
        if parsed.session.is_some() {
            conflicts.push("--session");
        }
        if parsed.continue_session {
            conflicts.push("--continue");
        }
        if parsed.resume {
            conflicts.push("--resume");
        }
        if !conflicts.is_empty() {
            eprintln!(
                "Error: --session-id cannot be combined with {}",
                conflicts.join(", ")
            );
            return ExitCode::from(1);
        }
        if !session_id_is_valid(id) {
            eprintln!(
                "Error: Session id must be non-empty, contain only alphanumeric characters, '-', '_', and '.', and start and end with an alphanumeric character"
            );
            return ExitCode::from(1);
        }
    }
    // `--theme <dir>`（ref `cli/args.ts:187-189`）：追加自定义主题目录，目录里的 `*.json`
    // 按上游主题格式载入并注册；`--no-themes` 时不加载（只留内置 `dark`/`light`）。
    // 与 `--use-theme` 配合：`--theme <dir> --use-theme <名字>` 即可用自定义主题。
    if !parsed.no_themes && !parsed.theme_dirs.is_empty() {
        let mut loaded: Vec<pi_tui::theme::Theme> = Vec::new();
        for dir in &parsed.theme_dirs {
            loaded.extend(pi_tui::theme::Theme::from_dir(std::path::Path::new(dir)));
        }
        if loaded.is_empty() {
            // 明确告知，不静默：给了目录却一个主题都没载入，用户需要知道。
            eprintln!(
                "Warning: no themes loaded from: {}（目录不存在或其中没有合法 *.json）",
                parsed.theme_dirs.join(", ")
            );
        }
        pi_tui::theme::register_custom(loaded);
    }
    // `--fork <path|id>`（ref `main.ts:367-390` + `session-manager.ts:1812-1867`）：
    // 把源会话的**全部非 header 条目**复制到当前目录下的新会话（含其它分支——
    // 这与 rpc 的 `fork` 只复制目标条目的祖先链不同），新 header 带
    // `parentSession`=源文件、`cwd`=当前目录、`id`=新生成的 id。
    if let Some(source_arg) = parsed.fork.clone() {
        let mut conflicts: Vec<&str> = Vec::new();
        if parsed.session.is_some() {
            conflicts.push("--session");
        }
        if parsed.continue_session {
            conflicts.push("--continue");
        }
        if parsed.resume {
            conflicts.push("--resume");
        }
        if parsed.no_session {
            conflicts.push("--no-session");
        }
        if !conflicts.is_empty() {
            eprintln!(
                "Error: --fork cannot be combined with {}",
                conflicts.join(", ")
            );
            return ExitCode::from(1);
        }
        let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
        let home = pi_cli::runtime::home_from(&|key| std::env::var(key).ok());
        let paths = pi_cli::runtime::resolve_paths(
            &|key| std::env::var(key).ok(),
            &home,
            parsed.session_dir.as_deref(),
            &cwd,
        );
        let source = match resolve_session_argument(&source_arg, &cwd, &paths) {
            Ok(path) => path,
            Err(error) => {
                eprintln!("{error}");
                return ExitCode::from(1);
            }
        };
        if let Some(id) = parsed.session_id.as_deref() {
            if find_existing_local_session_id(id, &cwd, &paths).is_some() {
                eprintln!("Session already exists with id '{id}'");
                return ExitCode::from(1);
            }
        }
        match fork_session_from_file(&source, &parsed) {
            Ok(path) => {
                // 切到新会话继续跑：设置 `--session` 等价的入口。
                parsed.session = Some(path.display().to_string());
            }
            Err(error) => {
                eprintln!("Error: {error}");
                return ExitCode::from(1);
            }
        }
    } else if let Some(arg) = parsed.session.clone() {
        if !looks_like_session_path(&arg) {
            let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
            let home = pi_cli::runtime::home_from(&|key| std::env::var(key).ok());
            let paths = pi_cli::runtime::resolve_paths(
                &|key| std::env::var(key).ok(),
                &home,
                parsed.session_dir.as_deref(),
                &cwd,
            );
            match resolve_session_argument(&arg, &cwd, &paths) {
                Ok(path) => parsed.session = Some(path.display().to_string()),
                Err(error) => {
                    eprintln!("{error}");
                    return ExitCode::from(1);
                }
            }
        }
    }
    // 上游的包管理/认证**子命令**（`pi install …`）未实现：`install` 这类首参数若被当成
    // 用户消息发给模型，是静默的语义错位。按 ref 的分发条件（只看**第一个原始参数**）
    // 显式拒绝。`pi-rs -p install` 里的 `install` 仍是消息。
    {
        let first_arg = std::env::args().nth(1);
        if let Some(name) = pi_cli::args::unsupported_subcommand(first_arg.as_deref()) {
            eprintln!(
                "pi-rs: 不支持的子命令：{name}（上游的包管理/认证子命令尚未实现；见 LIMITATIONS.md）"
            );
            return ExitCode::from(1);
        }
    }
    if let Some(code) = reject_unsupported(&parsed) {
        return code;
    }
    // 没有任何扩展时，未知 flag 无处认领 ⇒ 按 ref 报 `Unknown option(s)` 并退出 1。
    {
        let home = pi_cli::runtime::home_from(&|key| std::env::var(key).ok());
        let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
        let paths = pi_cli::runtime::resolve_paths(
            &|key| std::env::var(key).ok(),
            &home,
            parsed.session_dir.as_deref(),
            &cwd,
        );
        if let Some(message) = pi_cli::ext_tools::flags_without_extensions(&paths.agent_dir, &cwd) {
            eprintln!("Error: {message}");
            return ExitCode::from(1);
        }
    }
    // `--list-models [search]`：列出可用模型后退出（ref `cli/list-models.ts`）。
    if parsed.list_tools {
        return run_list_tools(&parsed);
    }
    if let Some(search) = parsed.list_models.clone() {
        return run_list_models(&parsed, &search);
    }

    let mode = parsed.app_mode(
        std::io::stdin().is_terminal(),
        std::io::stdout().is_terminal(),
    );
    // P9-1-D：扩展 ctx 快照（mode/hasUI/cwd）。必须在任何 `default_tools` 之前配置。
    {
        let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
        // F63/K：settings 诊断的去向依赖模式（TUI 进转录区、其余走 stderr）。
        let interactive = mode == pi_cli::args::AppMode::Interactive;
        let _ = TUI_MODE.set(interactive);
        // 运行期告警通道据此决定"入队给 TUI 渲染"还是"直接写 stderr"
        // （TUI 下 stderr 与画面共用 PTY，写进去会落在输入框那一行）。
        pi_cli::tui_notices::set_tui_mode(interactive);
        // 扩展宿主（`pi-ext-host`）跑在本进程内，它的运行期告警同样不能直接写 stderr：
        // TUI 下会落在输入框那一行。交给统一通道（非 TUI 时它自己回落 stderr）。
        pi_ext_host::set_warning_sink(|message| pi_cli::tui_notices::warn(message));
        let (mode_name, has_ui) = match mode {
            pi_cli::args::AppMode::Interactive => ("tui", true),
            pi_cli::args::AppMode::Rpc => ("rpc", true),
            pi_cli::args::AppMode::PrintJson | pi_cli::args::AppMode::PrintText => ("print", false),
        };
        pi_cli::ext_tools::configure_ctx(&cwd, mode_name, has_ui);
        // 主题列表（内置 + `--theme` 载入的自定义）在 `configure_ctx` 之后才能写入 ctx。
        pi_cli::ext_tools::set_ctx_themes(&pi_tui::theme::available_names());
        // 项目信任决定（`<agentDir>/trust.json`）：宿主启动**之前**必须就位，
        // 否则 `session_start` 里扩展读到的 `isProjectTrusted()` 是 false。
        {
            let agent_dir = pi_cli::runtime::resolve_paths(
                &|key| std::env::var(key).ok(),
                pi_cli::runtime::home_from(&|key| std::env::var(key).ok()).as_str(),
                parsed.session_dir.as_deref(),
                &cwd,
            )
            .agent_dir;
            let trusted = pi_core::trust::TrustStore::new(&agent_dir)
                .get(&cwd)
                .map(|decision| matches!(decision, Some(pi_core::trust::TrustDecision::Trusted)))
                .unwrap_or(false);
            pi_cli::ext_tools::update_ctx_project_trusted(trusted);
        }
        // 扩展的页脚/组件按 `render(width)` 排版（ref `footer.ts`），而 `session_start`
        // 在宿主启动时就派发 ⇒ 宽度必须在**建宿主之前**写进 ctx，否则扩展拿不到宽度。
        if let Ok((cols, _)) = crossterm::terminal::size() {
            pi_cli::ext_tools::update_ctx_width(cols as usize);
        }
        // 主题名也要在**建宿主之前**写进 ctx：扩展的 `theme.fg()` 按它选浅/深色表（F46/U3）。
        let agent_dir = pi_cli::runtime::resolve_paths(
            &|key| std::env::var(key).ok(),
            pi_cli::runtime::home_from(&|key| std::env::var(key).ok()).as_str(),
            parsed.session_dir.as_deref(),
            &cwd,
        )
        .agent_dir;
        let theme_setting = std::fs::read_to_string(agent_dir.join("settings.json"))
            .ok()
            .and_then(|text| pi_cli::settings::parse(&text).ok())
            .and_then(|settings| settings.theme);
        // ref `theme-controller.ts:60-72`：`theme` 写成 `"<light>/<dark>"` 时是 **auto**
        // 形式，按终端背景选其一。此前 pi-rs 直接当普通主题名用 ⇒ 取到
        // "light/dark" 这种不存在的主题、静默退回默认。
        // `--use-theme <name>` **优先于** `settings.json` 的 `theme`
        // （ref `cli/args.ts:190-195` 的 `useTheme`）：只影响本次运行，不动配置文件。
        let theme_setting = parsed.use_theme.clone().or(theme_setting);
        let theme_name = pi_cli::settings::resolve_theme_name(
            theme_setting.as_deref(),
            std::env::var("COLORFGBG").ok().as_deref(),
        );
        pi_cli::ext_tools::update_ctx_theme(&theme_name);
    }
    match mode {
        AppMode::PrintText => run_print(&parsed, false),
        AppMode::PrintJson => run_print(&parsed, true),
        AppMode::Rpc => run_rpc(&parsed),
        // 交互模式（P7-3/W2）：`--tui-mode fullscreen` 本批仍拒绝；`regular`（默认）在 TTY 下进最小 TUI。
        AppMode::Interactive => {
            // `--tui-mode fullscreen`：备用屏幕 + 可滚动视口（ref `TuiAltScreen`）。
            let fullscreen = parsed.tui_mode.as_deref() == Some("fullscreen");
            if !std::io::stdin().is_terminal() {
                eprintln!("pi-rs: 模式 interactive 需要 TTY（stdin 不是终端）；用 -p/--print 或 --mode rpc");
                return ExitCode::from(1);
            }
            let home = pi_cli::runtime::home_from(&|key| std::env::var(key).ok());
            let process_cwd =
                std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
            let paths = pi_cli::runtime::resolve_paths(
                &|key| std::env::var(key).ok(),
                &home,
                parsed.session_dir.as_deref(),
                &process_cwd,
            );
            // F52/D（真机 E5）：恢复会话时**工作目录取会话头里的 `cwd`**，
            // 不是进程 cwd。ref `core/session-manager.ts:1779`：
            // `const cwd = cwdOverride ?? (header ? getSessionHeaderCwd(header) : undefined) ?? process.cwd()`，
            // 之后 `sdk.ts:176` 用它建 agent（工具 cwd、页脚 cwd、分支名、项目指令发现全跟着它）。
            // 此前一律用进程 cwd ⇒ 在别的目录里 `-c` 时页脚显示 `no-branch`（进程 cwd 不在仓库里），
            // 而 TS 显示会话自己的 `(recover)`。
            // ref `main.ts:681-691`：显式 `--session` 的会话头 cwd 不存在时，
            // 交互模式先显示 Continue/Cancel 选择器；Continue 以当前 cwd 打开原会话，
            // Cancel/Esc/Ctrl+C 以退出码 0 结束且不启动正式 TUI。
            let cwd = if let Some((_session_path, recorded)) = missing_session_cwd_recorded(&parsed)
            {
                match pi_cli::startup_selector::prompt_missing_session_cwd(
                    &recorded,
                    &process_cwd.to_string_lossy(),
                ) {
                    Ok(pi_cli::startup_selector::StartupSelectorChoice::Continue) => process_cwd,
                    Ok(pi_cli::startup_selector::StartupSelectorChoice::Cancel) => {
                        return ExitCode::SUCCESS;
                    }
                    Err(error) => {
                        eprintln!("pi-rs: 会话工作目录确认失败：{error}");
                        return ExitCode::from(1);
                    }
                }
            } else {
                resumed_session_cwd(&parsed, &paths, &process_cwd).unwrap_or(process_cwd)
            };
            // 扩展可见的 `ctx.cwd` 必须是**生效**的工作目录（恢复会话时是会话头里的 cwd），
            // 否则扩展页脚的 `cwd (branch)` 用的是进程目录、分支名不出现（真机 G1）。
            pi_cli::ext_tools::update_ctx_cwd(&cwd);
            // 启动屏的 `[Context]` 段：复用 P6-1 的发现规则，只显示路径。
            let discovered =
                pi_core::project_context::load_project_context_files(&cwd, &paths.agent_dir);
            let mut state = pi_tui::TuiState::new(
                pi_core::VERSION,
                cwd.to_string_lossy().to_string(),
                "0.0%/0 (auto)",
            );
            // **项目信任警告**（ref `interactive-mode.ts:4070-4094` 的
            // `renderProjectTrustWarningIfNeeded`）：不受信任**且**存在需要信任的
            // 项目资源时，在会话区显示一条 warning 色提示，告诉用户资源被忽略、
            // 以及怎么改（`/trust`）。
            //
            // 此前完全没有这条提示：用户在项目里放了 `.pi/settings.json` 或
            // `.pi/skills`，却看不到任何"它们没生效"的说明——只能自己发现行为异常。
            state.project_trust_warning = {
                let trusted = pi_core::trust::TrustStore::new(&paths.agent_dir)
                    .get(&cwd)
                    .map(|decision| {
                        matches!(decision, Some(pi_core::trust::TrustDecision::Trusted))
                    })
                    .unwrap_or(false);
                !trusted && pi_core::trust::has_trust_requiring_project_resources(&cwd)
            };
            // F44/S4：页脚 cwd 的家目录缩写要用到它（ref `footer.ts:115-121` 的
            // `formatDisplayPath`）。此前 `home` 被解析出来却**从未写进 state** ⇒
            // 页脚永远显示完整路径（真机：TS `~\Desktop\OA-Mails`、我们显示全路径）。
            // `home_from` 已按 `HOME` → `USERPROFILE`（Windows）→ 其它回落解析。
            state.home = Some(home.clone());
            // `/login` 的 provider 列表必须在没有可用模型（parts=None）时也可用，
            // 故直接写到 state 上（`run()` 里若 parts 存在会用同一份覆盖，等价）。
            state.agent_dir = paths.agent_dir.clone();
            // ref `interactive-mode.ts:904/957`：`quietStartup` 关掉启动屏的 `Model scope:` 行与内置头部；
            // `--verbose`（ref `:405` 的 `options.verbose`）可覆盖。
            state.quiet_startup =
                pi_cli::settings::quiet_startup(&paths.agent_dir) && !parsed.verbose;
            // ref `core/settings-manager.ts:979`：`hideThinkingBlock ?? false`（默认**显示**）。
            state.hide_thinking_block = pi_cli::settings::hide_thinking_block(&paths.agent_dir);
            state.editor_padding_x = pi_cli::settings::editor_padding_x(&paths.agent_dir);
            // `/login` 候选 = `models.json` 的 provider ∪ 内置目录的 provider（ref 遍历的
            // 是含内置的运行时 registry；零配置的新机器也要能用 `/login`）。
            state.login_providers = pi_cli::runtime::login_provider_ids(&paths.agent_dir);
            state.context_files = discovered
                .files
                .iter()
                .map(|(path, _)| path.clone())
                .collect();
            // 状态区右侧的模型名：取 settings.json 的 `defaultModel`（run-tui 会写入 `mock-model`）。
            // 状态区右侧的模型段：ref `components/footer.ts:170-171` 取**已解析模型的 id**，
            // 缺省显示 `no-model`（不是取 settings 的 defaultModel）。TUI 路径尚未解析模型
            // （P7-4 W3 才接入 agent loop），这里先用 settings 的 defaultModel 近似，缺失则 `no-model`。
            // 主题：ref `settings-manager.ts:782-791` 的 `theme` 键（缺省 dark）。
            // 值含 `/` 时上游视为**自定义主题文件路径**（`getTheme()` 返 undefined）。
            // **只读一次**：`load_settings` 会打印 settings 校验警告（F63/D），
            // 调用两次就会让同一条警告在屏幕上出现两遍（实测 TUI 里出现 3 次，
            // 因为 `build_tui_agent_parts` 之后还会再读一次）。
            let startup_settings = load_settings(&paths).ok();
            if let Some(settings) = startup_settings.as_ref() {
                state.fullscreen_exit_output =
                    settings.fullscreen_exit_output_setting().to_string();
                state.fullscreen_scrollbar = settings.fullscreen_scrollbar_setting().to_string();
                state.fullscreen_copy_on_select = settings.fullscreen_copy_on_select_setting();
            }
            // ref `theme-controller.ts:60-72`：`theme` 是 `"<light>/<dark>"` 时属 **auto**
            // 形式，按终端背景选其一。此前这里先 `filter(BUILTIN.contains)`，
            // 而 `"light/dark"` 不是内置主题名 ⇒ 直接被过滤、回落默认（dark），
            // auto 形式等于完全没生效。现在先解析 auto，再校验结果是否是内置主题。
            // 原始设置留给 OSC 11 应答后用（见 `TuiState::theme_setting_for_background`）。
            state.theme_setting_for_background = startup_settings
                .as_ref()
                .and_then(|settings| settings.theme.clone());
            state.theme_name = {
                let theme_setting = parsed.use_theme.clone().or_else(|| {
                    startup_settings
                        .as_ref()
                        .and_then(|settings| settings.theme.clone())
                });
                let resolved = pi_cli::settings::resolve_theme_name(
                    theme_setting.as_deref(),
                    std::env::var("COLORFGBG").ok().as_deref(),
                );
                if pi_tui::theme::available_names().contains(&resolved) {
                    resolved
                } else {
                    pi_tui::theme::DEFAULT_NAME.to_string()
                }
            };
            state.model = startup_settings
                .as_ref()
                .and_then(|settings| settings.default_model.clone())
                .unwrap_or_else(|| "unknown".to_string());
            // W3-2：为 TUI 装配 agent 部件（与 print 路径同一批函数：settings 解析模型 →
            // models.json 校验/resolve → provider → 系统提示 → LoopConfig）。
            // 扩展 UI 上行通道必须在装配工具（会启动扩展宿主）之前注册。
            let ui_events = pi_cli::ext_tools::register_ui_channel();
            let ui_asks = pi_cli::ext_tools::register_ui_asks();
            // F279：TUI 的 `session_start` 必须推迟到主循环开始消费事件之后
            // （扩展在该事件里同步等 `host.action.call` 的回执，而回执由主循环发出）。
            pi_cli::ext_tools::defer_session_start_to_main_loop();
            // `build_tui_agent_parts` 的返回类型是 `Result` 但**没有 `Err` 路径**
            // （所有致命配置都在内部降级为"无模型进 TUI"，见 F63/B、F63/C）。
            // 用 `match` 而不是 `?`：`main` 不返回 `Result`。
            let agent_parts = match build_tui_agent_parts(&parsed, &paths, &cwd, &mut state) {
                Ok(parts) => parts,
                // 结构上不可达；保留分支只为满足类型（否则要把签名改成 `Option`，
                // 会牵动多处调用点，收益不成比例）。
                Err(_unreachable) => return ExitCode::from(1),
            };
            if let Some(name) = session_name.as_deref() {
                if let Some(parts_ref) = agent_parts.as_ref() {
                    if let Some(writer_mutex) = parts_ref.writer.as_ref() {
                        let write_result = writer_mutex
                            .lock()
                            .ok()
                            .map(|mut writer| writer.append_session_info(name));
                        if let Some(Err(error)) = write_result {
                            eprintln!("pi-rs: 写会话名称失败：{error}");
                            return ExitCode::from(1);
                        }
                    } else {
                        pi_cli::ext_tools::set_ctx_session_name(Some(name));
                    }
                }
            }

            let runtime = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime,
                Err(error) => {
                    // tokio runtime 创建失败是**环境性**故障（非配置），
                    // 此时队列里可能有 settings 诊断，刷出来避免静默。
                    eprintln!("pi-rs: 启动 TUI 失败：{error}");
                    if let Ok(mut pending) = pi_cli::settings::pending_diagnostics().lock() {
                        for message in pending.drain(..) {
                            eprintln!("Warning: {message}");
                        }
                    }
                    return ExitCode::from(1);
                }
            };
            // `/login` 成功后用它重建部件（ref `completeProviderAuthentication` 重建会话）：
            // 既让"无模型启动"的当次会话能对话，也刷新 `available_models` —— `/model` 与 `Ctrl+P`
            // 的候选取自这里；此前只在 `agent_parts.is_none()` 时才给 rebuild，于是**已有模型**时
            // 登录新 provider 后 `/model` 里看不到它的模型（真机反馈）。
            let rebuild: Option<pi_cli::tui::RebuildParts> = {
                let parsed_clone = parsed.clone();
                let paths_clone = paths.clone();
                let cwd_clone = cwd.clone();
                Some(Box::new(move || {
                    let mut scratch = pi_tui::TuiState::new(
                        env!("CARGO_PKG_VERSION"),
                        cwd_clone.to_string_lossy().to_string(),
                        "",
                    );
                    scratch.agent_dir = paths_clone.agent_dir.clone();
                    match build_tui_agent_parts(
                        &parsed_clone,
                        &paths_clone,
                        &cwd_clone,
                        &mut scratch,
                    ) {
                        Ok(Some(parts)) => Some((parts, scratch.model.clone())),
                        Ok(None) | Err(_) => None,
                    }
                }))
            };
            match runtime.block_on(async {
                pi_cli::tui::run(
                    state,
                    agent_parts,
                    rebuild,
                    Some(ui_events),
                    Some(ui_asks),
                    fullscreen,
                )
            }) {
                Ok(code) => ExitCode::from(u8::try_from(code).unwrap_or(1)),
                Err(error) => {
                    eprintln!("pi-rs: TUI 运行失败：{error}");
                    ExitCode::from(1)
                }
            }
        }
    }
}

/// rpc 模式：stdin 收命令、stdout 发响应与事件。〔`spec/h-rpc.md`〕
///
/// **运行时语义**：`prompt` 会**阻塞**到该次运行结束（期间把事件逐行写到 stdout），
/// 这与 TS 的异步派发不同——TS 的 `prompt` 响应先回、事件随后到；本实现把响应写在
/// 运行**之后**。差异已在 notes 记录，未按 TS 形状对齐。
/// 启动时的模型解析（B-b 接线）：按 ref `model-resolver.ts:622-717` 的五步回落。
///
/// 数据来源全部是文件读：
/// - `models.json`：可用模型列表（`providers.<id>.models[].id`）与 provider 级 `apiKey`；
/// - `auth.json`：已存凭据（键为 provider 名）；
/// - 环境变量：`<PROVIDER>_API_KEY`（大写、非字母数字转 `_`），以及 `settings.enabledModels` 作 scoped。
fn resolve_startup_model(
    parsed: &Args,
    settings: &pi_cli::settings::Settings,
    paths: &pi_cli::runtime::Paths,
) -> Result<(String, String), String> {
    use pi_cli::settings::{resolve_initial_model, ModelRef};

    let models_path = paths.agent_dir.join("models.json");
    let models_value: serde_json::Value = std::fs::read_to_string(&models_path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_else(|| serde_json::json!({}));

    let mut available: Vec<ModelRef> = Vec::new();
    let mut provider_api_key: Vec<String> = Vec::new();
    if let Some(providers) = models_value.get("providers").and_then(|v| v.as_object()) {
        for (provider, value) in providers {
            if value
                .get("apiKey")
                .and_then(|v| v.as_str())
                .is_some_and(|key| !key.trim().is_empty())
            {
                provider_api_key.push(provider.clone());
            }
            if let Some(models) = value.get("models").and_then(|v| v.as_array()) {
                for model in models {
                    if let Some(id) = model.get("id").and_then(|v| v.as_str()) {
                        available.push(ModelRef {
                            provider: provider.clone(),
                            id: id.to_string(),
                        });
                    }
                }
            }
        }
    }

    // 没有 models.json（只放 auth.json 的机器，例如 pi 盒子）时，候选来自**内置目录**：
    // 只加已认证 provider 的模型（未认证的选了也起不来）。
    if let Some(catalog) = pi_cli::runtime::load_builtin_catalog(&paths.agent_dir) {
        let authenticated = pi_cli::list_models::authenticated_providers(&paths.agent_dir, None);
        for (provider, model) in catalog.entries() {
            if authenticated.contains(provider) {
                available.push(ModelRef {
                    provider: provider.to_string(),
                    id: model.id.clone(),
                });
            }
        }
    }

    let auth_providers: Vec<String> = std::fs::read_to_string(paths.agent_dir.join("auth.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .and_then(|value| value.as_object().map(|map| map.keys().cloned().collect()))
        .unwrap_or_default();

    let has_auth = |provider: &str| -> bool {
        provider_api_key.iter().any(|item| item == provider)
            || auth_providers.iter().any(|item| item == provider)
            || pi_ai::credentials::provider_has_env_auth(provider)
    };

    let scoped: Vec<ModelRef> = settings
        .enabled_models
        .as_deref()
        .unwrap_or(&[])
        .iter()
        .filter_map(|entry| {
            let (provider, rest) = entry.split_once('/')?;
            Some(ModelRef {
                provider: provider.to_string(),
                id: rest.to_string(),
            })
        })
        .collect();

    // F63/D：**注册表类**检查（`defaultProvider`/`defaultModel`/`enabledModels` 条目/
    // `defaultTools` 名称）。放在这里是因为它是**所有入口共用**的唯一位置
    // （`--print`/TUI/`--mode rpc` 都先调本函数算模型），且此刻 `available` 刚算好。
    //
    // 枚举类（`defaultThinkingLevel`/`defaultProjectTrust`）不需要注册表，
    // 已在 `load_settings` 里报。此前注册表类**只有单元用例、未接进启动路径**
    // ⇒ 设置里写错的 provider 或工具名在真机上完全静默。
    //
    // 注册表口径 = 本函数算出的 `available`（已含内置目录）。
    {
        let pairs: Vec<(&str, &str)> = available
            .iter()
            .map(|model| (model.provider.as_str(), model.id.as_str()))
            .collect();
        // 已知工具名 = **内置工具集的实际名字**，不另建静态清单（会与 `print_mode` 分叉）。
        let tool_objects = pi_cli::print_mode::builtin_tools(parsed);
        let tool_names: Vec<&str> = tool_objects.iter().map(|tool| tool.name()).collect();
        for warning in pi_cli::settings::collect_registry_warnings(settings, &pairs, &tool_names) {
            let _ = warning.key;
            // 与 `load_settings` 的 `warn_once` 同一处理：**TUI 模式不能写 stderr**
            // （inline 下 stderr 直接画在首行，把启动屏挤下去——实测 `Model scope:`
            // 被这条警告顶掉，real-parity 4 格因此 different）。改入诊断队列，
            // 由 `tui::run` 在会话区呈现。
            if tui_mode() {
                pi_cli::settings::pending_diagnostics()
                    .lock()
                    .map(|mut list| list.push(warning.message))
                    .ok();
            } else {
                eprintln!("Warning: {}", warning.message);
            }
        }
    }

    let resolved = resolve_initial_model(
        parsed.provider.as_deref(),
        parsed.model.as_deref(),
        settings,
        &scoped,
        &available,
        parsed.continue_session || parsed.session.is_some(),
        &has_auth,
    )?;
    Ok((resolved.provider, resolved.id))
}

fn run_rpc(parsed: &Args) -> ExitCode {
    use std::io::BufRead;

    let home = pi_cli::runtime::home_from(&|key| std::env::var(key).ok());
    let cwd_for_paths = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
    let paths = pi_cli::runtime::resolve_paths(
        &|key| std::env::var(key).ok(),
        &home,
        parsed.session_dir.as_deref(),
        &cwd_for_paths,
    );
    if let Some(message) = missing_session_cwd_error(parsed, &cwd_for_paths) {
        eprintln!("{message}");
        return ExitCode::from(1);
    }
    let settings = match load_settings(&paths) {
        Ok(settings) => settings,
        Err(code) => return code,
    };
    let (provider_name, model_id) = match resolve_startup_model(parsed, &settings, &paths) {
        Ok(pair) => pair,
        Err(error) => {
            // F63/B3：**rpc 入口在无可用模型时不得退出**。
            // ref 的 rpc 仍启动协议循环并逐条应答（实测同一份坏 `models.json` 下
            // TS `rc=0`，每条请求回一个 `Unknown command` 风格的 error 响应）；
            // pi-rs 在此处 `ExitCode::from(1)` ⇒ 客户端拿不到任何应答。
            // 这里保留协议循环：每条请求回一个明确错误，然后正常收尾。
            warn_models(&error);
            return run_rpc_without_model(&error);
        }
    };
    let (provider_name, model_id) = (provider_name.as_str(), model_id.as_str());
    let models_path = paths.agent_dir.join("models.json");
    // 没有 models.json 是**正常状态**（只放 auth.json 的机器，例如 pi 盒子）：
    // 按空配置处理，模型从内置目录解析（`resolve_with_catalog` 支持只靠目录）。
    // F63/B：解析失败**不致命**（ref `core/model-config.ts:279-315` 返回空配置 + error），
    // 模型回退到内置目录；错误只打一条告警。
    let loaded_models = pi_cli::settings::load_models_config(&paths.agent_dir);
    if let Some(error) = &loaded_models.error {
        warn_models(error);
    }
    let config = loaded_models.config;
    let _ = &models_path;
    // P7-6am/M：先尝试加载内置模型目录，供 `resolve_with_catalog` 补齐 api/baseUrl。
    let catalog = load_builtin_catalog(&paths.agent_dir);
    let resolved = match config.resolve_with_catalog(provider_name, model_id, catalog.as_deref()) {
        Ok(resolved) => resolved,
        Err(error) => {
            // F63/B3：**无可用模型时 rpc 不退出**（ref 实测 `rc=0` 并逐条应答）。
            let reason = error.to_string();
            eprintln!("Warning: {reason}");
            return run_rpc_without_model(&reason);
        }
    };
    let provider = match pi_cli::runtime::build_provider(&resolved, parsed.api_key.clone()) {
        Ok(provider) => provider,
        Err(error) => {
            let reason = error.to_string();
            eprintln!("Warning: {reason}");
            return run_rpc_without_model(&reason);
        }
    };
    // 图片管线的模型级限制（`inputLimits.images.resize` 与非视觉提示）。
    pi_cli::runtime::apply_image_limits(&resolved);
    // `ctx.model` 是 **Model 对象**（ref `types.ts:327`），必须在扩展宿主启动 / `session_start`
    // 派发**之前**就写进 ctx——扩展在 `session_start` 里读它做页脚/组件排版。
    pi_cli::ext_tools::set_ctx_model_object(
        &resolved.model_id,
        &resolved.provider_name,
        resolved.reasoning,
        resolved.context_window,
    );
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("pi-rs: 起不了运行时：{error}");
            return ExitCode::from(1);
        }
    };
    // 共享状态：后台运行线程与主线程（读 stdin）都从这里取东西。
    let rpc_cwd = resumed_session_cwd(parsed, &paths, &cwd_for_paths)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
    // `--continue`/`--resume`：把最近的会话**读回来当上下文**并续写同一个文件。
    //
    // 以前 rpc 路径**完全没有**处理这两个开关（处理只在 print 路径，见本文件后面的
    // `newest_session_file` 一段），于是 `--continue` 对 rpc 是无效的：种子会话不会被
    // 当成当前会话，`get_tree` 看到的是新建的空会话（S28 暴露的）。
    // **启动时**固定"当前会话文件"（见 `RpcShared::loaded_session_path` 的说明）：
    // 必须在任何会话文件被创建之前取，否则 `newest_session_file` 会挑到本进程新建的那份。
    let mut rpc_loaded_session: Option<std::path::PathBuf> = None;
    // 启动时已加载会话的投影消息数（供 `get_state.messageCount` 直接复用，避免二次全量读+投影）。
    let mut rpc_initial_message_count: Option<(std::path::PathBuf, usize)> = None;
    let (rpc_writer, rpc_transcript, rpc_system_written) = if parsed.no_session {
        (None, Vec::new(), false)
    } else if parsed.continue_session || parsed.resume || parsed.session.is_some() {
        let Some(path) = parsed
            .session
            .as_deref()
            .map(std::path::PathBuf::from)
            .or_else(|| {
                pi_cli::session_writer::newest_session_file(
                    &paths.session_dir,
                    continue_cwd_filter(&paths, &cwd_for_paths),
                )
            })
        else {
            eprintln!(
                "pi-rs: 找不到可续写的会话文件（目录：{}）",
                paths.session_dir.display()
            );
            return ExitCode::from(1);
        };
        rpc_loaded_session = Some(path.clone());
        let file = match pi_core::session_io::SessionFile::read(&path) {
            Ok(file) => file,
            Err(error) => {
                eprintln!("pi-rs: 读会话文件失败：{error}");
                return ExitCode::from(1);
            }
        };
        // **压缩后必须用投影重建上下文**（与 print 路径同一规则、也与 ref 一致）：
        // 父链走法（`transcript()`）不会应用 `compaction`/`context_edit` 的投影规则，
        // 于是 `--continue` 续写会带着压缩前的原始消息、还丢掉压缩摘要 ⇒ 请求体多一条
        // （golden/S20c 的 C 层：golden 6 条、pi-rs 7 条）。`System` 仍按既有约定单独算。
        let transcript = match pi_core::agent::projection::build_session_projection(
            &file.entries,
            pi_core::agent::projection::LeafSelector::Unspecified,
        ) {
            Ok(projection) => {
                rpc_initial_message_count = Some((path.clone(), projection.messages.len()));
                projection
                    .messages
                    .into_iter()
                    .filter(|message| !matches!(message, pi_ai::message::Message::System { .. }))
                    .collect()
            }
            Err(error) => {
                eprintln!("pi-rs: 读会话消息失败：{error}");
                return ExitCode::from(1);
            }
        };
        // 文件里已经有 system 条目吗？（`transcript()` 会把它过滤掉，所以要直接看条目。）
        // 有→`system_written=true`，本轮就不再写第二条（golden 里续写只有一条 system）。
        let has_system = file.has_system_message();
        // ref `sdk.ts:196`：会话里没有 `thinking_level_change` 时**补一条**。
        // rpc 路径此前完全不写它（print 路径有），导致 S28 的 `get_tree.leafId` 与 TS 差一条。
        let had_thinking_level = file
            .entries
            .iter()
            .any(|entry| entry.kind() == "thinking_level_change");
        match pi_cli::session_writer::SessionWriter::open(&path) {
            Ok(mut writer) => {
                // F11：所有入口都要登记会话路径（`pi.appendEntry` 用），print/-c 同样包括。
                writer.set_chain(pi_cli::ext_tools::session_chain());
                writer.sync_ctx_identity();
                pi_cli::ext_tools::set_session_id(writer.session_id());
                if !had_thinking_level {
                    // ref `sdk.ts:230-254` 的完整链（会话内无条目 ⇒ 每模型 → settings → 内置）。
                    let level = pi_cli::thinking_selector::resolve_thinking_level_with_map(
                        None,
                        None,
                        settings
                            .model_thinking_levels
                            .as_ref()
                            .and_then(|map| map.get(&format!("{provider_name}/{model_id}")))
                            .map(String::as_str),
                        settings.default_thinking_level.as_deref(),
                        resolved.reasoning,
                        resolved.thinking_level_map.as_ref(),
                    )
                    .level;
                    if let Err(error) = writer.append_thinking_level_change(&level) {
                        eprintln!("pi-rs: 写 thinking_level_change 失败：{error}");
                        return ExitCode::from(1);
                    }
                }
                (Some(writer), transcript, has_system)
            }
            Err(error) => {
                eprintln!("pi-rs: 打开会话文件失败：{error}");
                return ExitCode::from(1);
            }
        }
    } else {
        (None, Vec::new(), false)
    };
    // 扩展的阻塞式 UI 对话框（select/confirm/input/editor）走官方 RPC 的
    // `extension_ui_request` / `extension_ui_response` 通道；必须在
    // `assemble_system_prompt` → `ensure_host` 启动扩展宿主之前登记接收端。
    let rpc_ui_asks = pi_cli::ext_tools::register_ui_asks();
    // rpc 与 print 用同一份系统提示（此前 rpc 只传 `--system-prompt` 开关值，默认为空）。
    let (rpc_sections, rpc_system_text, rpc_skills, rpc_templates) =
        assemble_system_prompt(parsed, &rpc_cwd, &paths.agent_dir);
    // ref `openai-completions.ts:1225`：`model.reasoning && compat.supportsDeveloperRole`。
    // 非标准服务商（opencode/deepseek/xai/zai/…）不支持 `developer`，只能发 `system`。
    let instruction_role = resolved.instruction_role();
    let _unused_guard = if false {
        Some("developer".to_string())
    } else {
        None
    };
    let rpc_available_thinking_levels: Vec<String> = pi_cli::thinking_selector::supported_levels(
        resolved.reasoning,
        resolved.thinking_level_map.as_ref(),
    )
    .into_iter()
    .map(str::to_string)
    .collect();
    let rpc_model_json = serde_json::json!({
        "id": resolved.model_id.clone(),
        "name": resolved.name.clone().unwrap_or_else(|| resolved.model_id.clone()),
        "api": resolved.api.clone(),
        "provider": resolved.provider_name.clone(),
        "baseUrl": resolved.base_url.clone(),
        "reasoning": resolved.reasoning,
        "input": resolved.input_supported.clone(),
        "cost": {
            "input": rate_json(resolved.rates.input),
            "output": rate_json(resolved.rates.output),
            "cacheRead": rate_json(resolved.rates.cache_read),
            "cacheWrite": rate_json(resolved.rates.cache_write),
        },
        "contextWindow": resolved.context_window,
        "maxTokens": resolved.max_tokens,
    });
    let shared = std::sync::Arc::new(pi_cli::rpc_session::RpcShared {
        provider: std::sync::Mutex::new(provider),
        tools: {
            let tools = pi_cli::print_mode::default_tools(parsed);
            pi_cli::stages::mark("host_ready");
            std::sync::Mutex::new(tools)
        },
        cwd: rpc_cwd,
        settings: settings.clone(),
        current_model: std::sync::Mutex::new(pi_cli::rpc_session::RpcCurrentModel {
            provider: resolved.provider_name.clone(),
            model_id: resolved.model_id.clone(),
            context_window: resolved.context_window,
            max_tokens: resolved.max_tokens,
            reasoning: resolved.reasoning,
            api: resolved.api.clone(),
            supports_images: resolved.input_supported.iter().any(|kind| kind == "image"),
            instruction_role: instruction_role.clone(),
            available_thinking_levels: rpc_available_thinking_levels.clone(),
            model_json: rpc_model_json.clone(),
        }),
        context_window: resolved.context_window,
        model: resolved.model_id.clone(),
        skills: rpc_skills,
        agent_dir: paths.agent_dir.clone(),
        prompt_templates: rpc_templates,
        sections: rpc_sections.clone(),
        system_sections: rpc_sections.into_iter().collect(),
        api: resolved.api.clone(),
        reasoning: resolved.reasoning,
        retry: settings.retry_settings(),
        bash_cancel: std::sync::Mutex::new(None),
        steering_mode: std::sync::Mutex::new(settings.steering_mode()),
        follow_up_mode: std::sync::Mutex::new(settings.follow_up_mode()),
        available_thinking_levels: rpc_available_thinking_levels,
        auto_compaction_enabled: std::sync::atomic::AtomicBool::new(
            settings
                .resolved_compaction_settings(&resolved.provider_name, &resolved.model_id)
                .enabled,
        ),
        auto_retry_enabled: std::sync::atomic::AtomicBool::new(settings.retry_settings().enabled),
        retry_cancel: std::sync::Mutex::new(None),
        instruction_role: instruction_role.clone(),
        supports_images: resolved.input_supported.iter().any(|kind| kind == "image"),
        // `images.blockImages`（ref `settings-manager.ts:1320-1322`，默认 false）。
        block_images: settings
            .images
            .as_ref()
            .and_then(|images| images.block_images)
            .unwrap_or(false),
        model_json: rpc_model_json,
        // rpc 的初始档位同样走完整链（此前写死 `medium`）。
        level: std::sync::Mutex::new(
            pi_cli::thinking_selector::resolve_thinking_level_with_map(
                None,
                None,
                settings
                    .model_thinking_levels
                    .as_ref()
                    .and_then(|map| map.get(&format!("{provider_name}/{model_id}")))
                    .map(String::as_str),
                settings.default_thinking_level.as_deref(),
                resolved.reasoning,
                resolved.thinking_level_map.as_ref(),
            )
            .level,
        ),
        system_written: std::sync::Mutex::new(rpc_system_written),
        // 会话 id/文件名在**启动时**就确定（TS 亦如此）；`--no-session` 时不预生成。
        precomputed_session: if parsed.no_session {
            None
        } else {
            Some(pi_cli::session_writer::precompute_session(
                &paths.session_dir,
            ))
        },
        // `--continue` 且原会话里没有 system 时，本轮写的那条 system 要 announce
        // （print 路径同样的规则；新建会话的首轮不 announce）。
        announce_system: std::sync::atomic::AtomicBool::new(
            (parsed.continue_session || parsed.resume) && !rpc_system_written,
        ),
        system: {
            // F68：rpc 路径同样让 `ctx.getSystemPrompt()` 有值。
            pi_cli::ext_tools::set_ctx_system_prompt(&rpc_system_text);
            Some(rpc_system_text)
        },
        max_tokens: resolved.max_tokens,
        provider_name: provider_name.to_string(),
        model_id: model_id.to_string(),
        steering: std::sync::Arc::new(pi_core::agent::PendingQueue::new()),
        follow_up: std::sync::Arc::new(pi_core::agent::PendingQueue::new()),
        cancel: std::sync::Mutex::new(tokio_util::sync::CancellationToken::new()),
        // 续写时先装入既有 transcript；`written` 相应置成它的长度（既有条目已在盘上）。
        written: std::sync::Mutex::new(rpc_transcript.len()),
        transcript: std::sync::Mutex::new(rpc_transcript),
        message_count_cache: std::sync::Mutex::new(
            rpc_initial_message_count.map(|(path, count)| (path, count, 0, 0)),
        ),
        session: std::sync::Mutex::new(rpc_writer),
        busy: std::sync::atomic::AtomicBool::new(false),
        compacting: std::sync::atomic::AtomicBool::new(false),
        pending_ui_requests: std::sync::Mutex::new(std::collections::HashMap::new()),
        busy_lock: std::sync::Mutex::new(()),
        busy_gate: std::sync::Condvar::new(),
        out: std::sync::Mutex::new(Box::new(std::io::stdout())),
        // 安全阀 2s：正常情况这段只持续到工具的首条进度上报（微秒级）；工具卡死时不让命令响应陪等。
        section: pi_core::agent::section::SectionGate::new(std::time::Duration::from_secs(2)),
        runtime: std::sync::Arc::new(runtime),
        session_dir: if parsed.no_session {
            None
        } else {
            Some(paths.session_dir.clone())
        },
        loaded_session_path: rpc_loaded_session,
    });
    pi_cli::rpc_session::start_ui_ask_bridge(shared.clone(), rpc_ui_asks);
    // 外部 UI 帧通道要在 `session_start` 之前就绪：扩展可能在启动事件里 notify/setStatus。
    let (ui_frame_tx, ui_frame_rx) = std::sync::mpsc::channel::<pi_ext_host::client::UiFrame>();
    pi_cli::ext_tools::set_external_ui_sink(Some(ui_frame_tx));
    let shared_ui = shared.clone();
    std::thread::spawn(move || {
        while let Ok(frame) = ui_frame_rx.recv() {
            if let Some(line) = pi_cli::rpc_session::ui_frame_json(&frame) {
                shared_ui.write_line(&line);
            }
        }
    });
    // F25：启动期就把 writer 建好（只建内存数据），让 `session_start` 派发时扩展能拿到会话路径。
    // 否则 rpc 的 `appendEntry` 永远落空（`p9_f11_entry_paths::rpc_entry_writes_append_entry`）。
    shared.materialize_writer();
    if let Some(name) = parsed.name.as_deref().map(str::trim) {
        if let Ok(mut guard) = shared.session.lock() {
            if let Some(writer) = guard.as_mut() {
                if let Err(error) = writer.append_session_info(name) {
                    eprintln!("pi-rs: 写会话名称失败：{error}");
                    return ExitCode::from(1);
                }
            }
        }
    }
    // 无论新会话、`--session` 还是 `--no-session`，宿主启动后都要派发一次 `session_start`
    // （ref `main.ts:319` 在 RPC 循环前 `await session.bindExtensions(...)`）。
    //
    // **但不能在主线程同步阻塞派发**：`session_start` 里的扩展会 `await ctx.ui.select/input/confirm/editor`
    // 发阻塞式 UI 询问，而 RPC 客户端的 `extension_ui_response` 是写到 stdin 的——
    // 必须由主线程的 stdin 循环调用 `route_extension_ui_response` 才能唤醒它。若主线程停在 1306 同步等
    // `session_start`，第 3 个对话框就会死锁（实测 `t_rpc_extension_ui` 300s 超时只收到 2 个请求）。
    // 反过来若让 `emit_session_start_with` 自行异步 spawn、主线程不等，后续 `/start` 命令又会抢在
    // `session_start` handler 之前执行（实测 `t_f253` 偶发 `no session_start`）。
    //
    // 对齐 TUI 的双线程 + Condvar 方案：后台线程同步跑完 `session_start` 并置位 `startup_flush_done`；
    // 主线程立即进入 stdin 循环，`extension_ui_response` 即刻路由；普通用户命令先等
    // `startup_flush_done`（有界超时防扩展永久挂起拖死命令处理）。
    let startup_flush_done =
        std::sync::Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
    {
        let done = std::sync::Arc::clone(&startup_flush_done);
        let has_session = shared
            .session
            .lock()
            .map(|guard| guard.is_some())
            .unwrap_or(false);
        let _ = std::thread::Builder::new()
            .name("pi-rpc-session-start".to_string())
            .spawn(move || {
                if has_session {
                    pi_cli::ext_tools::flush_pending_session_start();
                } else {
                    pi_cli::ext_tools::dispatch_startup_without_session();
                }
                if let Ok(mut flag) = done.0.lock() {
                    *flag = true;
                    done.1.notify_all();
                }
            });
    }
    let session = pi_cli::rpc_session::RpcSession::new(shared.clone());

    let stdin = std::io::stdin();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        // `extension_ui_response` 只回应对话框请求、不触发新回合，绝不等待 `session_start`
        // （否则 `session_start` 等对话框、`extension_ui_response` 等 `session_start` 自锁）。
        let is_ui_response = serde_json::from_str::<serde_json::Value>(&line)
            .ok()
            .and_then(|value| {
                value
                    .get("type")
                    .and_then(serde_json::Value::as_str)
                    .map(|kind| kind == "extension_ui_response")
            })
            .unwrap_or(false);
        if !is_ui_response {
            if let Ok(flag) = startup_flush_done.0.lock() {
                let _ = startup_flush_done.1.wait_timeout_while(
                    flag,
                    std::time::Duration::from_secs(30),
                    |ready| !*ready,
                );
            }
        }
        session.handle(&line);
    }
    // **退出前派发 `session_shutdown` 并把扩展动作帧处理完**（F61/37）。
    //
    // 与 `--print`（F61/36）和 TUI 同一约束：三个入口必须一致。
    // 只在 `session_shutdown` 里 `appendEntry` 的扩展，缺了这一步条目**必然丢失**。
    // 顺序：先派发事件（宿主还活着、能收动作帧），再关宿主；各带 1s 上限防扩展卡死。
    pi_cli::ext_tools::emit_session_shutdown_sync(
        "rpc_exit",
        None,
        std::time::Duration::from_secs(1),
    );
    pi_cli::ext_tools::shutdown_session_sink(std::time::Duration::from_secs(2));
    pi_cli::ext_tools::shutdown_host(std::time::Duration::from_secs(1));
    ExitCode::SUCCESS
}

/// 没有可用模型时的 rpc：**跑同一个 stdin/stdout 协议循环**，逐条回错误。
///
/// 为什么单独一个函数而不是让 `run_rpc` 走完整装配：`RpcShared` 的 `provider`
/// 字段是必需的（`Arc<dyn Provider>`），占位实现要连带构造 `ResolvedModel`
/// 的全部字段（`api`/`base_url`/`rates`/`headers` …），属无依据的推断。
/// ref 在无模型时也没有真正的会话能力——实测每条请求都回 `Unknown command`。
/// 这里让协议层活着、每条请求回一条 `success:false`，客户端不会"无应答"。
fn run_rpc_without_model(reason: &str) -> ExitCode {
    use std::io::{BufRead, Write};
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        // 取出请求 id（协议要求响应带同一个 id）；解析失败就回 id=null。
        let id = serde_json::from_str::<serde_json::Value>(line)
            .ok()
            .and_then(|value| value.get("id").cloned())
            .unwrap_or(serde_json::Value::Null);
        let response = serde_json::json!({
            "id": id,
            "type": "response",
            "success": false,
            "error": format!("No models available: {reason}"),
        });
        if writeln!(stdout, "{response}").is_err() {
            break;
        }
        if stdout.flush().is_err() {
            break;
        }
    }
    ExitCode::SUCCESS
}

/// 费率 → JSON 数值。
///
/// **整数值要发成整数**：`serde_json` 会把 `f64` 的 `1.0` 渲染成 `1.0`，
/// 而 TS 的 `models.json` 里是整数 `1`——JSON 文本上二者不同，比较器按文本比，
/// S16 的 `get_state`/`set_model` 因此判为不同。
fn rate_json(value: f64) -> serde_json::Value {
    if value.fract() == 0.0 && value.abs() < 9_007_199_254_740_992.0 {
        serde_json::json!(value as i64)
    } else {
        serde_json::json!(value)
    }
}

/// 组装系统提示：sections + 按 `text.ts:15-21` 拼接后的正文。
///
/// **rpc 与 print 必须用同一份**——此前 rpc 只传了 `--system-prompt` 开关值（默认为空），
/// 于是 rpc 场景的会话文件里**根本没有 system 条目**（S09a/S09b/S10/S11 恒少 1 条），
/// 而且发给模型的请求也缺了系统提示。
///
/// `PI_PACKAGE_DIR` 与 TS 同义（`config.ts:389-393`）：差分时 runner 指向 TS 包目录，
/// 这样 docs 段的三个路径才能与 golden 一致。
/// `assemble_system_prompt` 的返回：段落、拼接后的正文、已加载技能、已加载 prompt template。
/// （用别名避免 `clippy::type_complexity`。）
type AssembledSystemPrompt = (
    Vec<(String, String)>,
    String,
    Vec<pi_core::skills::Skill>,
    Vec<pi_core::prompt_templates::PromptTemplate>,
);

fn assemble_system_prompt(
    parsed: &Args,
    cwd: &std::path::Path,
    agent_dir: &std::path::Path,
) -> AssembledSystemPrompt {
    // `PI_PACKAGE_DIR` 是**差分时**用来对齐 golden 的（指向 TS 包目录）。
    //
    // 生产环境不设它，此前会直接取空串 ⇒ docs 段拼成 `/README.md`、`/docs`、`/examples`
    // ——根目录下的**不存在**路径，模型照着去读必然失败（实测请求体里就是这三个）。
    // ref 用的是 `getReadmePath()`/`getDocsPath()`，始终基于真实包目录。
    //
    // 回退顺序：可执行文件旁（单机部署，`docs/` 或 `README.md` 在那儿）→ 仓库 URL
    // （发布产物是单二进制，没有随附文档时让模型读线上文档，总比读不存在的路径好）。
    let package_dir = std::env::var("PI_PACKAGE_DIR")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .or_else(|| {
            std::env::current_exe().ok().and_then(|exe| {
                let dir = exe.parent()?.to_path_buf();
                let has_docs = dir.join("docs").is_dir() || dir.join("README.md").is_file();
                has_docs.then(|| dir.display().to_string())
            })
        })
        .unwrap_or_else(|| "https://github.com/nivrrex/pi-rust/tree/main".to_string());
    let selected_tools = pi_cli::print_mode::default_tools(parsed)
        .iter()
        .map(|tool| tool.name().to_string())
        .collect::<Vec<String>>();
    // 工具定义表 = 全部内置 prompt 定义 + 同名扩展覆盖（含空 snippet 覆盖与独立 guidelines）；
    // 查找只按上方 active `selected_tools` 进行（ref `definitionRegistry` → `toolSnippets/toolGuidelines`）。
    let mut merged_tool_prompts = pi_core::system_prompt::builtin_tool_prompts();
    merged_tool_prompts.extend(pi_core::system_prompt::optional_builtin_tool_prompts());
    for override_prompt in pi_cli::ext_tools::extension_prompt_overrides() {
        if let Some(slot) = merged_tool_prompts
            .iter_mut()
            .find(|item| item.name == override_prompt.name)
        {
            *slot = override_prompt;
        } else {
            merged_tool_prompts.push(override_prompt);
        }
    }
    // **项目信任决定**：按 ref `resolveProjectTrusted`（`project-trust.ts:46-96`）的顺序，
    // 而不是只看 `trust.json`：
    //   ① 显式覆盖（`--trust`/`--no-trust` 未实现，传 `None`）；
    //   ② 没有需要信任才能生效的项目资源 ⇒ 直接可信（不打扰）；
    //   ③ **扩展的 `project_trust` 裁决**（第一个给 yes/no 的胜出）；
    //   ④ `trust.json` 已保存的决定；
    //   ⑤ `defaultProjectTrust`（always/never/ask）；
    //   ⑥ ask + 有 UI ⇒ 询问；ask + 无 UI ⇒ 不可信（fail closed）。
    //
    // 此前只做了 ④，缺 ②③⑤⑥：于是空目录也会去读 trust.json、扩展完全无法参与
    // 信任决策、`defaultProjectTrust` 设置被忽略。
    let trust_store = pi_core::trust::TrustStore::new(agent_dir);
    let saved_decision = match trust_store.get(cwd) {
        Ok(decision) => decision,
        Err(error) => {
            // 读取失败只打警告，不让启动失败——与 ref 的 fail closed 一致。
            eprintln!("Warning: project trust could not be read: {error}");
            None
        }
    };
    // ③ 需要宿主在跑：先按需启动（`default_tools` 会幂等地复用同一个宿主）。
    let extension_verdict = if pi_core::trust::has_trust_requiring_project_resources(cwd) {
        let _ = pi_cli::print_mode::default_tools(parsed);
        pi_cli::ext_tools::emit_project_trust(cwd)
    } else {
        None
    };
    // 扩展要求 `remember` ⇒ 把裁决写进 trust.json（ref `:62-65`）。
    if let Some(verdict) = extension_verdict.as_ref() {
        if verdict.remember {
            let _ = trust_store.set_many(&[pi_core::trust::TrustUpdate {
                path: cwd.to_path_buf(),
                decision: Some(if verdict.trusted {
                    pi_core::trust::TrustDecision::Trusted
                } else {
                    pi_core::trust::TrustDecision::Untrusted
                }),
            }]);
        }
    }
    let project_trusted = pi_core::trust::resolve_project_trusted(
        // ref `cli/args.ts:229-232` 的 `projectTrustOverride`：
        // `--approve`/`-a` ⇒ `Some(true)`、`--no-approve`/`-na` ⇒ `Some(false)`。
        // 它是第一级裁决，优先于扩展裁决、`trust.json` 与 `defaultProjectTrust`。
        // 此前这里恒传 `None`，而两个 flag 又被塞进 `unsupported` ⇒ 传了就报错，
        // 但 `--help` 里明明列着它们。
        parsed.project_trust_override,
        pi_core::trust::has_trust_requiring_project_resources(cwd),
        extension_verdict,
        saved_decision,
        pi_core::trust::DefaultProjectTrust::parse(
            // 这里没有 `Settings` 实例（装配阶段只拿到了 agent_dir）⇒ 直接读文件。
            // 解析失败按未设置处理（与 ref 的 `?? "ask"` 一致，不让坏配置阻断启动）。
            std::fs::read_to_string(agent_dir.join("settings.json"))
                .ok()
                .and_then(|text| pi_cli::settings::parse(&text).ok())
                .and_then(|settings| settings.default_project_trust)
                .as_deref(),
        ),
        // 这里问不了用户（装配阶段、且 print 模式无 UI）：有 UI 的询问留待后续批次。
        false,
        || None,
    )
    .trusted;
    // 技能：`--no-skills` 时跳过发现（ref `resource-loader.ts:468-470`）；诊断逐条打 stderr
    // （前缀照 `main.ts:98-104`），有 error 诊断则退出码 1（`main.ts:896-905`）。
    // `resources_discover` 要在技能发现和模板发现之前算一次（两类路径都来自它）。
    pi_cli::ext_tools::ensure_host(agent_dir, cwd);
    let discovered = pi_cli::ext_tools::emit_resources_discover(cwd, "startup");
    let loaded_skills_result = if parsed.no_skills {
        pi_core::skills::SkillsResult::default()
    } else {
        // 项目级技能目录 `<cwd>/.pi/skills` 需要项目受信任（ref `resource-loader.ts:1029/1043`）。
        // 受信任时按"显式路径"追加在同名去重链末尾——`load_skills` 的 `add` 先到先得，
        // 用户级 `<agentDir>/skills` 仍然优先（与 ref 的发现顺序一致）。
        let mut paths = parsed.skill_paths.clone();
        if project_trusted {
            let project_skills = cwd.join(".pi/skills");
            if project_skills.is_dir() {
                paths.push(project_skills.to_string_lossy().to_string());
            }
        }
        // 扩展贡献的技能目录（`resources_discover`，ref `agent-session.ts:2940-2965`）。
        paths.extend(discovered.skill_paths.iter().cloned());
        pi_core::skills::load_skills(cwd, agent_dir, &paths)
    };
    for diagnostic in &loaded_skills_result.diagnostics {
        eprintln!("Warning: {}", diagnostic.message);
    }
    let loaded_skills = loaded_skills_result.skills.clone();
    // prompt template（ref `prompt-templates.ts:222-298`）：`-np` 时跳过发现；
    // 项目目录 `<cwd>/.pi/prompts` 与 skills 同因不受信任而不加载。
    // `resources_discover` 的 `promptPaths` 与技能同源（ref `agent-session.ts:2955-2965`
    // 会把三类路径一起交给资源加载器）。
    let mut template_paths = parsed.prompt_template_paths.clone();
    template_paths.extend(discovered.prompt_paths.iter().cloned());
    let loaded_templates_result = pi_core::prompt_templates::load_prompt_templates(
        cwd,
        agent_dir,
        &template_paths,
        !parsed.no_prompt_templates,
        project_trusted,
    );
    for diagnostic in &loaded_templates_result.diagnostics {
        eprintln!("Warning: {}", diagnostic.message);
    }
    let loaded_templates = loaded_templates_result.templates.clone();
    // F73：把模板与技能清单下发给扩展宿主（`pi.getCommands()` 的后两类，
    // ref `agent-session.ts:3031-3044`）。宿主握手晚于这里，所以此时填进 ctx 即生效。
    pi_cli::ext_tools::set_ctx_prompt_commands(
        &loaded_templates
            .iter()
            .map(|template| (template.name.clone(), template.description.clone()))
            .collect::<Vec<_>>(),
    );
    pi_cli::ext_tools::set_ctx_skill_commands(
        &loaded_skills
            .iter()
            .map(|skill| (skill.name.clone(), skill.description.clone()))
            .collect::<Vec<_>>(),
    );
    // ref `skills.ts:356`：`disableModelInvocation` 的技能不进 system 提示
    // （仍留在 `loaded_skills` 里供 `/skill:` 显式调用）。
    let available_skills: Vec<pi_core::system_prompt::AvailableSkill> = loaded_skills_result
        .skills
        .iter()
        .filter(|skill| !skill.disable_model_invocation)
        .map(|skill| pi_core::system_prompt::AvailableSkill {
            name: skill.name.clone(),
            description: skill.description.clone(),
            location: skill.file_path.clone(),
        })
        .collect();
    let sections = pi_core::system_prompt::build_sections(&pi_core::system_prompt::SectionsInput {
        cwd: cwd.to_string_lossy().to_string(),
        package_dir,
        selected_tools,
        tool_prompts: merged_tool_prompts,
        prompt_guidelines: Vec::new(),
        append_system_prompt: parsed.append_system_prompt.join("\n\n"),
        // 项目指令文件（AGENTS.md 等）的发现规则：ref `core/resource-loader.ts:71-157`。
        // 读失败告警由本模块统一输出到 stderr（与 ref 的 console.error 同通道；
        // rpc 协议走 stdout，stderr 是独立诊断通道，见 rpc-client.ts:101-104）。
        context_files: {
            // `--no-context-files` / `-nc` ⇒ 不加载（ref `resource-loader.ts:515-521`）。
            if parsed.no_context_files {
                Vec::new()
            } else {
                let discovered =
                    pi_core::project_context::load_project_context_files(cwd, agent_dir);
                for warning in &discovered.warnings {
                    eprintln!("{warning}");
                }
                discovered.files
            }
        },
        skills: available_skills,
        custom_prompt: parsed.system_prompt.clone(),
    });
    let text = pi_core::system_prompt::render_system_text(&sections);
    (sections, text, loaded_skills, loaded_templates)
}

/// `--list-models [search]`：打印可用模型表后退出 0（ref `cli/list-models.ts:37-115`）。
///
/// 数据源是 `<agentDir>/models.json` 与内置目录的并集；没有可用模型时输出上游同一段
/// "No models available" 提示（`core/auth-guidance.ts:16-20`）。
/// `--list-tools`：内置工具在前、扩展工具按名字排序，输出 `name  source  description`。
fn run_list_tools(parsed: &Args) -> ExitCode {
    let builtin = pi_cli::print_mode::builtin_tools(parsed);
    // `pi.getAllTools()` 的数据源也要在 `--list-tools` 模式下可用（宿主启动时读 ctx 快照；
    // 缺这一步时 `pi-subagent` 的启动漂移检查会在 `--list-tools` 里误报缺内置工具）。
    let all_builtin = pi_cli::print_mode::all_builtin_tools(parsed);
    pi_cli::ext_tools::set_ctx_builtin_tools(&all_builtin, &builtin);
    let agent_dir = {
        let env = |key: &str| std::env::var(key).ok();
        let home = pi_cli::runtime::home_from(&env);
        pi_cli::runtime::resolve_paths(&env, &home, None, std::path::Path::new(".")).agent_dir
    };
    let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
    let extensions = pi_cli::ext_tools::extension_tools(&agent_dir, &cwd);
    // 这些模式不建会话：宿主启动后再显式派发一次 `session_start`（ref 也会构造 session 后派发）。
    pi_cli::ext_tools::dispatch_startup_without_session();
    println!("{:<24} {:<10} description", "name", "source");
    for row in pi_cli::ext_tools::collect_rows(&builtin, &extensions) {
        println!("{:<24} {:<10} {}", row.name, row.source, row.description);
    }
    ExitCode::SUCCESS
}

fn run_list_models(parsed: &Args, search: &str) -> ExitCode {
    let home = pi_cli::runtime::home_from(&|key| std::env::var(key).ok());
    let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
    let paths = pi_cli::runtime::resolve_paths(
        &|key| std::env::var(key).ok(),
        &home,
        parsed.session_dir.as_deref(),
        &cwd,
    );
    let models_json = std::fs::read_to_string(paths.agent_dir.join("models.json")).ok();
    let catalog = pi_cli::runtime::load_builtin_catalog(&paths.agent_dir);
    // 可用 provider：`auth.json` 里有凭据的、`models.json` 里配了 `apiKey` 的、
    // 或对应环境变量已设置的（ref 的 `getAvailable` 只返回已认证 provider 的模型）。
    let authenticated =
        pi_cli::list_models::authenticated_providers(&paths.agent_dir, models_json.as_deref());
    let rows = pi_cli::list_models::collect_models(
        models_json.as_deref(),
        catalog.as_deref(),
        &authenticated,
    );
    if rows.is_empty() {
        println!(
            "No models available. Use /login to log into a provider via OAuth or API key. See:"
        );
        // **`docs_dir()` 返回的已经是 docs 目录本身**（不是包根），
        // 所以这里只能 `join(文件名)`。此前写成 `{}/docs/providers.md` 会**多拼一层**
        // ⇒ 打印出 `<agentDir>/docs/providers.md` 这种并不存在的路径（实测该目录不存在），
        // 用户照着找只会扑空。`push_no_models_notice` 一直是对的（用 `docs.join(…)`）。
        let docs = docs_dir(&paths.agent_dir);
        println!("  {}", docs.join("providers.md").display());
        println!("  {}", docs.join("models.md").display());
        return ExitCode::SUCCESS;
    }
    let filtered = pi_cli::list_models::filter_models(rows, search);
    if filtered.is_empty() {
        println!("No models matching \"{search}\"");
        return ExitCode::SUCCESS;
    }
    println!("{}", pi_cli::list_models::render_table(&filtered));
    ExitCode::SUCCESS
}

/// print 模式（text / json）。返回进程退出码。〔print-mode.ts:143-161〕
fn expand_print_prompt(
    text: &str,
    skills: &[pi_core::skills::Skill],
    templates: &[pi_core::prompt_templates::PromptTemplate],
) -> String {
    // ref `agent-session.ts:1797-1821,1646-1651`：先 `/skill:`、后模板；读失败报错后原样放行。
    let expanded = match pi_core::skills::expand_skill_command(text, skills) {
        Ok(Some(text)) => text,
        Ok(None) => text.to_string(),
        Err((path, message)) => {
            eprintln!("Error: {message} ({path})");
            text.to_string()
        }
    };
    pi_core::prompt_templates::expand_prompt_template(&expanded, templates)
}

fn run_print(parsed: &Args, json: bool) -> ExitCode {
    let process_cwd = match std::env::current_dir() {
        Ok(dir) => dir,
        Err(error) => {
            eprintln!("pi-rs: 取不到当前目录：{error}");
            return ExitCode::from(1);
        }
    };
    let home = pi_cli::runtime::home_from(&|key| std::env::var(key).ok());
    let paths = pi_cli::runtime::resolve_paths(
        &|key| std::env::var(key).ok(),
        &home,
        parsed.session_dir.as_deref(),
        &process_cwd,
    );
    if let Some(message) = missing_session_cwd_error(parsed, &process_cwd) {
        eprintln!("{message}");
        return ExitCode::from(1);
    }
    // 恢复显式 `--session <path>` 时工作目录取会话头里的 cwd（ref `sdk.ts:176` +
    // `session-manager.ts:1779`），系统提示/工具/`@file` 都跟着它。
    let cwd = resumed_session_cwd(parsed, &paths, &process_cwd).unwrap_or(process_cwd);
    // `@file`：文本拼在用户消息**之前**，图片作为附件随首条消息发出
    // （ref `buildInitialMessage` 的 `fileText` / `fileImages`）。
    let collected = match pi_cli::file_args::collect_file_args(&parsed.file_args, &cwd) {
        Ok(collected) => collected,
        Err(message) => {
            eprintln!("Error: {message}");
            return ExitCode::from(1);
        }
    };
    // ref `main.ts:66-95,873-883` + `cli/initial-message.ts:20-41`：非 TTY stdin 取
    // `data.trim() || undefined`；stdin、fileText 与第一个位置参数直接拼接为 initialMessage，
    // 首个位置参数从剩余消息列表 shift 掉，剩余项随后逐条发送。
    let stdin_content = if std::io::stdin().is_terminal() {
        None
    } else {
        let mut raw = String::new();
        match std::io::stdin().read_to_string(&mut raw) {
            Ok(_) => {
                let trimmed = raw.trim();
                (!trimmed.is_empty()).then(|| trimmed.to_string())
            }
            Err(error) => {
                eprintln!("Error: 读取管道 stdin 失败：{error}");
                return ExitCode::from(1);
            }
        }
    };
    let mut message_iter = parsed.messages.iter();
    let mut prompt_parts: Vec<&str> = Vec::new();
    if let Some(text) = stdin_content.as_deref() {
        prompt_parts.push(text);
    }
    if !collected.text.is_empty() {
        prompt_parts.push(&collected.text);
    }
    if let Some(first) = message_iter.next() {
        prompt_parts.push(first);
    }
    let prompt = prompt_parts.concat();
    let extra_prompts: Vec<String> = message_iter.cloned().collect();
    let prompt_images = collected.images;

    // 模型解析顺序：命令行 → settings.json 的 defaultProvider/defaultModel →
    // `defaultModelPerProvider` 内置表 → `models.json` 里第一个可用模型
    // （`resolve_initial_model` 末尾的 `available.first()`），四级都有实现。
    let settings = match load_settings(&paths) {
        Ok(settings) => settings,
        Err(code) => return code,
    };
    let (provider_name, model_id) = match resolve_startup_model(parsed, &settings, &paths) {
        Ok(pair) => pair,
        Err(_error) => {
            print_no_model_error(&paths.agent_dir);
            return ExitCode::from(1);
        }
    };
    let (provider_name, model_id) = (provider_name.as_str(), model_id.as_str());

    let models_path = paths.agent_dir.join("models.json");
    // F63/B：解析失败**不致命**（ref `core/model-config.ts:279-315`），回退内置目录。
    let loaded_models = pi_cli::settings::load_models_config(&paths.agent_dir);
    if let Some(error) = &loaded_models.error {
        warn_models(error);
    }
    let config = loaded_models.config;
    let _ = &models_path;
    // P7-6am/M：先尝试加载内置模型目录，供 `resolve_with_catalog` 补齐 api/baseUrl。
    let catalog = load_builtin_catalog(&paths.agent_dir);
    let resolved = match config.resolve_with_catalog(provider_name, model_id, catalog.as_deref()) {
        Ok(resolved) => resolved,
        Err(error) => {
            eprintln!("pi-rs: {error}");
            return ExitCode::from(1);
        }
    };
    let provider = match pi_cli::runtime::build_provider(&resolved, parsed.api_key.clone()) {
        Ok(provider) => provider,
        Err(error) => {
            eprintln!("pi-rs: {error}");
            return ExitCode::from(1);
        }
    };

    // 图片管线的模型级限制（F300）。
    pi_cli::runtime::apply_image_limits(&resolved);
    // 系统提示：按 `system-prompt.ts` 的规则组装，再按 `text.ts:15-21` 拼接。
    //
    // **`PI_PACKAGE_DIR` 与 TS 同义**（`config.ts:389-393`）：差分时 runner 会把它指向
    // TS 包目录，这样 docs 段里的三个路径才能与 golden 一致（golden 记的是绝对路径）。
    // 生产环境应指向 pi-rs 自己的包目录——这一步**尚未实现**，见 notes 的已知缺口。
    let (sections, system_text, loaded_skills, loaded_templates) =
        assemble_system_prompt(parsed, &cwd, &paths.agent_dir);

    let run_cwd = cwd.clone();
    // json 模式必须**实时**输出（外部要能在运行中等到事件）；text 模式不需要。
    let sink: Arc<dyn pi_core::agent::EventSink> = if json {
        Arc::new(pi_cli::print_mode::StdoutJsonSink)
    } else {
        Arc::new(pi_cli::print_mode::NoopEventSink)
    };
    let mut written: usize = 0;
    // `--continue`/`--resume` 时从已有会话重建的消息；非继续时为空。
    let mut initial_messages: Vec<pi_ai::message::Message> = Vec::new();
    // 启动时已加载的会话条目（供 pre-prompt 压缩检查 / LoopConfig / 回合后压缩复用，
    // 避免同一文件被完整解析多次）。
    let mut resumed_entries: Option<Vec<pi_core::session::SessionEntry>> = None;
    // `--continue` 且会话里原先**没有 system** 时，本轮会补写一条 system 条目——
    // 它是本轮的待处理消息，循环要 announce 它（golden/S17 的 B 层有两对消息事件）。
    let mut announce_system = false;
    // 推理模型才发这两项（golden/S16 实测；S01 等非推理场景不出现）：
    // system 的角色用 `developer`（`openai-completions.ts:1225`），
    // 思考等级下发成 `reasoning_effort`（`:925-928`）。
    // ref `openai-completions.ts:1225`：`model.reasoning && compat.supportsDeveloperRole`。
    // 只按 `reasoning` 判定会漏掉 compat——opencode/deepseek/xai/zai/moonshot/together/
    // cerebras/nvidia/ant-ling 这些"非标准"服务商**不支持** `developer` 角色，只能发 `system`。
    let instruction_role = resolved.instruction_role();
    // **下发 provider 的档位**（ref `openai-completions.ts:891`/`:928-930` 取自
    // `options.reasoningEffort`）。此前这里写死 `medium`，与页脚显示的档位脱节：
    // `settings.json` 的 `defaultThinkingLevel=high` 只改了页脚，模型仍收到 `medium`。
    let reasoning_effort = if resolved.reasoning {
        Some(
            pi_cli::thinking_selector::resolve_thinking_level_with_map(
                None,
                None,
                settings
                    .model_thinking_levels
                    .as_ref()
                    .and_then(|map| map.get(&format!("{provider_name}/{model_id}")))
                    .map(String::as_str),
                settings.default_thinking_level.as_deref(),
                resolved.reasoning,
                resolved.thinking_level_map.as_ref(),
            )
            .level,
        )
    } else {
        None
    };
    let session_writer = if parsed.no_session {
        None
    } else if parsed.continue_session || parsed.resume || parsed.session.is_some() {
        // **续写**：显式 `--session <path>` 优先；否则找会话目录里**最新**的 `.jsonl`。
        // 显式路径此前被忽略（只用于模型解析），导致 `--session` 实际新开空会话。
        // golden/S14 实测：续写后会话里只有**一条** `session`、没有重复的 `model_change`，
        // 且 `system` 只出现一次——所以 `open` 不写 header/system 条目。
        let explicit = parsed.session.as_deref().map(std::path::PathBuf::from);
        let Some(path) = explicit.or_else(|| {
            pi_cli::session_writer::newest_session_file(
                &paths.session_dir,
                continue_cwd_filter(&paths, &cwd),
            )
        }) else {
            eprintln!(
                "pi-rs: 找不到可续写的会话文件（目录：{}）",
                paths.session_dir.display()
            );
            return ExitCode::from(1);
        };
        let had_thinking_level = match pi_core::session_io::SessionFile::read(&path) {
            Ok(file) => {
                // ref `sdk.ts:196`：会话里**没有** `thinking_level_change` 时才补一条。
                let had = file
                    .entries
                    .iter()
                    .any(|entry| entry.kind() == "thinking_level_change");
                // 会话里**没有** system 消息时，工具声明需要补一条（`agent-loop.ts` 的 declareToolChanges）。
                let had_system = file.entries.iter().any(|entry| {
                    matches!(
                        entry,
                        pi_core::session::SessionEntry::Message {
                            message: pi_ai::message::Message::System { .. },
                            ..
                        }
                    )
                });
                // **压缩后必须用投影重建上下文**（ref 一律走 `buildSessionProjection()`）：
                // 父链走法（`transcript()`）不会应用 `compaction`/`context_edit` 的投影规则，
                // 压缩后的那一轮会带着压缩前的原始消息再发一次（golden/S19 第 3 条请求即此差异）。
                // `System` 仍按既有约定单独计（`written = 1 + initial_messages.len()`）。
                initial_messages = match pi_core::agent::projection::build_session_projection(
                    &file.entries,
                    pi_core::agent::projection::LeafSelector::Unspecified,
                ) {
                    Ok(projection) => projection
                        .messages
                        .into_iter()
                        .filter(|message| {
                            !matches!(message, pi_ai::message::Message::System { .. })
                        })
                        .collect(),
                    // **不再静默丢消息**：条目读不回就明确失败（以前 `.ok()` 会让它无声消失）。
                    Err(error) => {
                        eprintln!("pi-rs: 读会话消息失败：{error}");
                        return ExitCode::from(1);
                    }
                };
                resumed_entries = Some(file.entries);
                Some((had, had_system))
            }
            Err(error) => {
                eprintln!("pi-rs: 读会话失败（{}）：{error}", path.display());
                return ExitCode::from(1);
            }
        };
        // 已加载的那几条消息**已经在文件里**（外加一条 system），所以 `written` 从它们起算。
        written = 1 + initial_messages.len();
        let had_system_for_flush = had_thinking_level
            .map(|(_, had_system)| had_system)
            .unwrap_or(false);
        match pi_cli::session_writer::SessionWriter::open(&path) {
            Ok(mut writer) => {
                // F11：TUI `-c` 恢复同样要登记会话路径。
                writer.set_chain(pi_cli::ext_tools::session_chain());
                writer.sync_ctx_identity();
                pi_cli::ext_tools::set_session_id(writer.session_id());
                // F30：续写时若会话里**已有** system 条目，就不会走 `append_system_message`
                // （它的末尾才会 flush 延后的 `session_start`）⇒ 这里补一次，否则扩展在
                // `-c` / `--session` 下永远收不到 `session_start`。`flush` 是幂等的。
                if had_system_for_flush {
                    pi_cli::stages::mark("host_started");
                    pi_cli::ext_tools::flush_pending_session_start();
                    pi_cli::stages::mark("session_start_flushed");
                }
                // **json 模式仍要打印 header 行**：golden/S14 的事件流里，第二阶段的开头
                // 又是一条 `{"type":"session",…}`（第 15 行）。会话**文件**里不重复写，
                // 但**事件流**里每次运行都要打印一次——我 `open` 分支漏了这句。
                if json {
                    println!("{}", writer.header_line());
                }

                // **提示词前的压缩检查**（ref `agent-session.ts:1693-1698`：发提示词前先用
                // `skipAbortedCheck=false` 查一次，"接住被中止的响应"——被中止的回合不会走到回合后的
                // 检查）。这里与回合后那次**共用同一份判定与执行**（`overflow_outcome` 的
                // `skip_aborted_check` 参数 + `perform_auto_compaction`），不另写一套。
                // 这里的 `writer` 就是刚打开的续写会话（不必再经 `session_writer`）。
                // 直接复用启动时已加载的 entries，不再重复全量读取同一文件。
                let mut pre_compacted = false;
                if let Some(entries) = resumed_entries.as_deref() {
                    let assistant = entries.iter().rev().find_map(|entry| {
                        if let pi_core::session::SessionEntry::Message {
                            message: pi_ai::message::Message::Assistant(assistant),
                            ..
                        } = entry
                        {
                            Some((**assistant).clone())
                        } else {
                            None
                        }
                    });
                    if let Some(assistant) = assistant {
                        let config = pi_cli::auto_compaction::CompactionConfig {
                            settings: settings.resolved_compaction_settings(
                                &resolved.provider_name,
                                &resolved.model_id,
                            ),
                            context_window: resolved.context_window,
                            model: resolved.model_id.clone(),
                            model_provider: provider_name.to_string(),
                            model_max_tokens: resolved.max_tokens,
                            model_reasoning: resolved.reasoning,
                            thinking_level: Some(
                                pi_cli::thinking_selector::resolve_thinking_level_with_map(
                                    None,
                                    None,
                                    settings
                                        .model_thinking_levels
                                        .as_ref()
                                        .and_then(|map| {
                                            map.get(&format!("{provider_name}/{model_id}"))
                                        })
                                        .map(String::as_str),
                                    settings.default_thinking_level.as_deref(),
                                    resolved.reasoning,
                                    resolved.thinking_level_map.as_ref(),
                                )
                                .level,
                            ),
                        };
                        if let Some(plan) = pi_cli::auto_compaction::auto_compaction_plan(
                            entries, &config, &assistant, false,
                        ) {
                            match tokio::runtime::Builder::new_current_thread()
                                .enable_all()
                                .build()
                            {
                                Ok(runtime) => {
                                    // ref `:2761-2769`：**先** `prepareCompaction`，拿到方案才发
                                    // `compaction_start`；给不出方案时一个事件都不发（否则会出现
                                    // "只有 start 没有 end"——`--mode json` 实测过）。
                                    let has_cut_point =
                                        pi_core::agent::compaction::prepare_compaction(
                                            entries,
                                            &config.settings,
                                        )
                                        .ok()
                                        .flatten()
                                        .is_some();
                                    if has_cut_point {
                                        // `compaction_start` 在摘要调用之前发（ref `:2769` 早于 `:2828`）。
                                        println!(
                                            "{}",
                                            serde_json::json!({
                                                "type": "compaction_start",
                                                "reason": plan.reason,
                                            })
                                        );
                                    }
                                    match runtime.block_on(
                                        pi_cli::auto_compaction::perform_auto_compaction(
                                            entries,
                                            &config,
                                            None,
                                            Some(plan.reason),
                                            plan.will_retry,
                                            Some(&pi_cli::print_mode::StdoutJsonSink),
                                            provider.as_ref(),
                                            &mut writer,
                                        ),
                                    ) {
                                        Ok(Some(run)) => {
                                            // **压缩后的上下文要交给本轮循环**（ref 压缩后用投影重建 `agent.state.messages`）：
                                            // 否则提示词请求里仍是压缩前的原始消息、还丢掉压缩摘要（golden/S13D 的 C 层即此）。
                                            initial_messages = run.messages.clone();
                                            pre_compacted = true;
                                            println!(
                                                "{}",
                                                serde_json::json!({
                                                    "type": "compaction_end",
                                                    "reason": plan.reason,
                                                    "result": run.result_event,
                                                    "aborted": false,
                                                    "willRetry": plan.will_retry,
                                                })
                                            );
                                        }
                                        Ok(None) => {}
                                        Err(error) => {
                                            // ref `:2872-2879`：失败要发 `compaction_end`（带按 reason
                                            // 加前缀的 `errorMessage`），与 start 成对。
                                            let message = if plan.reason == "overflow" {
                                                format!("Context overflow recovery failed: {error}")
                                            } else {
                                                format!("Auto-compaction failed: {error}")
                                            };
                                            if has_cut_point {
                                                println!(
                                                    "{}",
                                                    serde_json::json!({
                                                        "type": "compaction_end",
                                                        "reason": plan.reason,
                                                        "result": serde_json::Value::Null,
                                                        "aborted": false,
                                                        "willRetry": false,
                                                        "errorMessage": message,
                                                    })
                                                );
                                            }
                                            eprintln!("pi-rs: 提示词前压缩失败：{error}");
                                        }
                                    }
                                }
                                Err(error) => {
                                    eprintln!("pi-rs: 起不了运行时（提示词前压缩）：{error}")
                                }
                            }
                        }
                    }
                }
                if let Some((had_thinking, had_system)) = had_thinking_level {
                    if !had_thinking {
                        if let Err(error) = writer.append_thinking_level_change("off") {
                            eprintln!("pi-rs: 写 thinking_level_change 失败：{error}");
                        }
                    }
                    if !had_system {
                        announce_system = true;
                        let tools = pi_cli::print_mode::default_tools(parsed);
                        let tools_added = pi_core::agent::tools_added_json(&tools);
                        let tools_added_raw = pi_core::agent::tools_added_raw(&tools);
                        if let Err(error) =
                            writer.append_system_message(&sections, &tools_added, &tools_added_raw)
                        {
                            eprintln!("pi-rs: 写 system 消息失败：{error}");
                        }
                    }
                    if !had_thinking || !had_system {
                        // 文件刚被追加过条目：内存条目视图已过期，交给后续按需重读。
                        resumed_entries = None;
                    }
                }
                if pre_compacted {
                    resumed_entries = None;
                }
                Some(writer)
            }
            Err(error) => {
                eprintln!("pi-rs: 打开会话失败（{}）：{error}", path.display());
                return ExitCode::from(1);
            }
        }
    } else {
        // 初始思考等级：**推理模型 `medium`、其余 `off`**
        // （`defaults.ts:3` 的 `DEFAULT_THINKING_LEVEL` + `agent-session.ts:2325` 的
        // `clampThinkingLevel(model, level)`——非推理模型被夹成 `off`）。
        // golden 实测：S01/S09a（非推理）`off`、S16（reasoning: true）`medium`。
        let thinking_level = pi_cli::thinking_selector::resolve_thinking_level_with_map(
            None,
            None,
            settings
                .model_thinking_levels
                .as_ref()
                .and_then(|map| map.get(&format!("{provider_name}/{model_id}")))
                .map(String::as_str),
            settings.default_thinking_level.as_deref(),
            resolved.reasoning,
            resolved.thinking_level_map.as_ref(),
        )
        .level;
        // `--session-id` 给定时用它建会话（ref `main.ts` 的 `createSessionManager`）。
        match pi_cli::session_writer::SessionWriter::create_with_id(
            &paths.session_dir,
            &run_cwd,
            provider_name,
            model_id,
            &thinking_level,
            parsed.session_id.as_deref(),
        ) {
            Ok(mut writer) => {
                // 扩展 `pi.appendEntry` 需要会话文件路径。
                writer.set_chain(pi_cli::ext_tools::session_chain());
                writer.sync_ctx_identity();
                pi_cli::ext_tools::set_session_id(writer.session_id());
                // F30/S1：print 下 `session_start` 由下面的 `append_system_message` 触发派发，
                // 必须在它之前把 ctx usage 初值填好（TS 实测 `{tokens:0, window, percent:0}`）。
                if resolved.context_window > 0 {
                    pi_cli::ext_tools::update_ctx_usage(
                        Some(0),
                        resolved.context_window,
                        Some(0.0),
                    );
                }
                if json {
                    println!("{}", writer.header_line());
                }
                // **`written` 是"真的写了几条"**：没有 `--system-prompt` 时 system 条目
                // 仍然按组装好的 sections 写（golden 的 system 条目是
                // `content: ""` + `sections` + `toolsAdded`）。
                pi_cli::stages::mark("default_tools_begin");
                let tools = pi_cli::print_mode::default_tools(parsed);
                pi_cli::stages::mark("default_tools_done");
                let tools_added = pi_core::agent::tools_added_json(&tools);
                let tools_added_raw = pi_core::agent::tools_added_raw(&tools);
                match writer.append_system_message(&sections, &tools_added, &tools_added_raw) {
                    Ok(()) => written += 1,
                    Err(error) => eprintln!("pi-rs: 写 system 消息失败：{error}"),
                }
                Some(writer)
            }
            Err(error) => {
                eprintln!("pi-rs: 建会话失败：{error}");
                None
            }
        }
    };
    let mut session_writer = session_writer;
    if let Some(name) = parsed.name.as_deref().map(str::trim) {
        if let Some(writer) = session_writer.as_mut() {
            if let Err(error) = writer.append_session_info(name) {
                eprintln!("pi-rs: 写会话名称失败：{error}");
                return ExitCode::from(1);
            }
        } else {
            pi_cli::ext_tools::set_ctx_session_name(Some(name));
        }
    }

    // F30/S1：print 路径同样要在宿主派发 `session_start`（以及回合内事件）之前把
    // `ctx.getContextUsage()` 的初值填上——TS 实测是 `{tokens:0, window, percent:0}`。
    // 之前只有 TUI 分支做了，print 下扩展读到的是 `null/null/null`。
    if resolved.context_window > 0 {
        pi_cli::ext_tools::update_ctx_usage(Some(0), resolved.context_window, Some(0.0));
    }
    // P5-3c：自动压缩参数（没有会话文件时不接——没有可压缩的上下文）。
    let compaction = session_writer
        .as_ref()
        .map(|_| pi_cli::auto_compaction::CompactionConfig {
            settings: settings
                .resolved_compaction_settings(&resolved.provider_name, &resolved.model_id),
            context_window: resolved.context_window,
            model: resolved.model_id.clone(),
            model_provider: provider_name.to_string(),
            model_max_tokens: resolved.max_tokens,
            model_reasoning: resolved.reasoning,
            // ref `sdk.ts:230-254` 的完整链（会话 → 每模型 → settings 默认 → 内置）：
            // 此前写死 `medium`，于是 `settings.json` 的 `defaultThinkingLevel`
            // 只影响页脚、不影响压缩摘要请求带的档位。
            thinking_level: Some(
                pi_cli::thinking_selector::resolve_thinking_level_with_map(
                    None,
                    None,
                    settings
                        .model_thinking_levels
                        .as_ref()
                        .and_then(|map| map.get(&format!("{provider_name}/{model_id}")))
                        .map(String::as_str),
                    settings.default_thinking_level.as_deref(),
                    resolved.reasoning,
                    resolved.thinking_level_map.as_ref(),
                )
                .level,
            ),
        });
    let system_tools_previous = resumed_entries
        .take()
        .map(|entries| pi_core::agent::last_declared_tools(&entries))
        .or_else(|| {
            session_writer
                .as_ref()
                .and_then(|writer| pi_core::session_io::SessionFile::read(writer.path()).ok())
                .map(|file| pi_core::agent::last_declared_tools(&file.entries))
        })
        .unwrap_or_default();
    let run = pi_cli::print_mode::PrintRun {
        provider,
        prompt_images,
        model: resolved.model_id.clone(),
        api: resolved.api.clone(),
        provider_name: provider_name.to_string(),
        system: {
            // F68：print/json 路径同样让 `ctx.getSystemPrompt()` 有值。
            pi_cli::ext_tools::set_ctx_system_prompt(&system_text);
            Some(system_text)
        },
        system_sections: sections.iter().cloned().collect(),
        writer: session_writer,
        written,
        initial_messages,
        system_tools_previous,
        context_window: resolved.context_window,
        compaction,
        announce_system,
        instruction_role,
        reasoning_effort,
        reasoning_model: resolved.reasoning,
        thinking_budgets: settings.thinking_budgets_for_request(),
        retry: settings.retry_settings(),
        steering_mode: if settings.steering_mode() == "all" {
            pi_core::agent::DrainMode::All
        } else {
            pi_core::agent::DrainMode::OneAtATime
        },
        follow_up_mode: if settings.follow_up_mode() == "all" {
            pi_core::agent::DrainMode::All
        } else {
            pi_core::agent::DrainMode::OneAtATime
        },
        supports_images: resolved.input_supported.iter().any(|kind| kind == "image"),
        prompt: expand_print_prompt(&prompt, &loaded_skills, &loaded_templates),
        extra_prompts: extra_prompts
            .iter()
            .map(|item| expand_print_prompt(item, &loaded_skills, &loaded_templates))
            .collect(),
        max_completion_tokens: resolved.max_tokens,
        cwd,
        tools: collected_tools(parsed),
        output: if json {
            pi_cli::print_mode::PrintOutput::Json
        } else {
            pi_cli::print_mode::PrintOutput::Text
        },
        sink: sink.clone(),
    };
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("pi-rs: 起不了运行时：{error}");
            return ExitCode::from(1);
        }
    };
    // 会话文件在**运行之前**建好：json 模式的**事件流首行**就是会话头
    // （golden/S01 的 `events.jsonl` 第 1 行是 `{"type":"session",…}`），
    // 所以必须先把 header 打出去，再让循环开始发事件。
    let (stdout, stderr, code, _messages) = runtime.block_on(run.execute());
    // `agent_end` 已由 `print_mode` 在**每轮结束**时派发（早于 settle），这里不再重复。
    if !json {
        // json 模式的正文已由 sink 逐事件写出（实时），此处不再重复输出。
        print!("{stdout}");
    }
    for line in stderr {
        eprintln!("{line}");
    }
    // **退出前派发 `session_shutdown` 并把扩展动作帧处理完**（F61/36）。
    //
    // TUI 路径早已如此（`tui.rs` 的 `emit_session_shutdown_sync("quit")` →
    // `shutdown_host`），print 路径此前**两条都没做** ⇒ 只在 `session_shutdown` 里
    // `appendEntry` 的扩展，条目**必然丢失**（单次即可复现，不需要并发条件；
    // LIMITATIONS 里那条"8 路并行偶发丢条目"的同类现象也指向这里）。
    //
    // 顺序不能反：先派发事件（此时宿主还活着、能收动作帧），再关宿主。
    // 两者各带 1s 上限，避免扩展卡死拖住退出（与 TUI 路径同量级）。
    pi_cli::ext_tools::emit_session_shutdown_sync(
        "print_exit",
        None,
        std::time::Duration::from_secs(1),
    );
    pi_cli::ext_tools::shutdown_host(std::time::Duration::from_secs(1));
    ExitCode::from(code)
}

/// 读 `settings.json`：文件缺失按"没有设置"处理，解析失败则报错退出。
/// W3-2：给 TUI 装配 `AgentParts`（与 print 路径同一批函数，避免两套装配漂移）。
///
/// 失败时返回 `Err(退出码)`（调用方直接 `return`）。副作用：把状态行的模型段设为**已解析模型的 id**
/// （ref `components/footer.ts:170-171` 取 `state.model?.id`，而不是 settings 的 `defaultModel`）。
/// `--session-id` 的格式校验（ref `session-manager.ts:268-274` 的 `assertValidSessionId`）：
/// 非空、只含字母数字与 `-_.`、且首尾是字母数字。
fn session_id_is_valid(id: &str) -> bool {
    let bytes = id.as_bytes();
    let Some(first) = bytes.first() else {
        return false;
    };
    let Some(last) = bytes.last() else {
        return false;
    };
    let alnum = |byte: &u8| byte.is_ascii_alphanumeric();
    if !alnum(first) || !alnum(last) {
        return false;
    }
    bytes
        .iter()
        .all(|byte| alnum(byte) || matches!(byte, b'-' | b'_' | b'.'))
}

/// `--fork <path|id>`：把源会话的全部条目复制成一个新会话（返回新文件路径）。
///
/// 语义照 ref `session-manager.ts:1812-1867` 的 `SessionManager.forkFrom`：
/// - 读源文件的**全部非 header 行**并原样复制（**包括其它分支**——这与 rpc `fork`
///   只复制目标条目的祖先链不同）；
/// - 新 header：`parentSession` = 源文件路径、`cwd` = 当前目录、`id` = 新 UUID、
///   `timestamp` = 现在。
///
/// 源文件不存在时报 `No session found matching '<arg>'`（ref `main.ts:387`）。
fn fork_session_from_file(
    source: &std::path::Path,
    parsed: &Args,
) -> Result<std::path::PathBuf, String> {
    let text = std::fs::read_to_string(source).map_err(|_not_found| {
        format!(
            "Cannot fork: source session file is empty or invalid: {}",
            source.display()
        )
    })?;
    // 剥 BOM（Windows 编辑器会加），与 `SessionFile::parse` 同一处理。
    let text = pi_core::session_io::SessionFile::strip_bom(&text);
    let mut header_seen = false;
    let mut body = String::new();
    for line in text.lines().filter(|line| !line.trim().is_empty()) {
        // 只跳过**第一条** session header；其余行原样复制（未知类型也保留）。
        if !header_seen {
            if let Ok(value) = serde_json::from_str::<serde_json::Value>(line) {
                if value.get("type").and_then(|v| v.as_str()) == Some("session") {
                    header_seen = true;
                    continue;
                }
            }
        }
        body.push_str(line);
        body.push('\n');
    }
    if !header_seen {
        return Err(format!(
            "Cannot fork: source session has no header: {}",
            source.display()
        ));
    }
    let cwd = std::env::current_dir().map_err(|error| error.to_string())?;
    let home = pi_cli::runtime::home_from(&|key| std::env::var(key).ok());
    let paths = pi_cli::runtime::resolve_paths(
        &|key| std::env::var(key).ok(),
        &home,
        parsed.session_dir.as_deref(),
        &cwd,
    );
    std::fs::create_dir_all(&paths.session_dir).map_err(|error| error.to_string())?;
    let id = parsed
        .session_id
        .clone()
        .unwrap_or_else(|| uuid::Uuid::now_v7().to_string());
    let stamp = pi_core::timefmt::now_unix_millis();
    let file = paths.session_dir.join(format!("{stamp}_{id}.jsonl"));
    let header = serde_json::json!({
        "type": "session",
        "version": pi_core::session::CURRENT_SESSION_VERSION,
        "id": id,
        "timestamp": pi_core::timefmt::unix_millis_to_iso8601(stamp),
        "cwd": cwd.to_string_lossy(),
        "parentSession": source.display().to_string(),
    });
    let content = format!("{}\n{body}", header);
    std::fs::write(&file, content).map_err(|error| error.to_string())?;
    Ok(file)
}

/// print/json/rpc 模式下无可用模型时的报错：逐字对齐 ref `core/auth-guidance.ts:16-20`
/// （`No models available. … See:` + 两行 docs 路径），退出码 1。
fn print_no_model_error(agent_dir: &std::path::Path) {
    // **必须走 `docs_dir()`**，不能直接 `agent_dir.join("docs")`：
    // 后者拿不到 `PI_DOCS_DIR`、可执行文件旁的 `docs/`、以及最后的 GitHub URL 回退，
    // 于是打印出 `<agentDir>/docs/providers.md` 这种**并不存在**的路径（实测该目录不存在），
    // 用户照着找只会扑空。`push_no_models_notice` 用的是 `docs_dir`，两边应一致。
    let docs = docs_dir(agent_dir);
    eprintln!("No models available. Use /login to log into a provider via OAuth or API key. See:");
    eprintln!("  {}", docs.join("providers.md").display());
    eprintln!("  {}", docs.join("models.md").display());
}

/// 无可用模型时的启动提示，逐字对齐 ref `core/auth-guidance.ts:16-20` 的
/// `formatNoModelsAvailableMessage()`（TS 侧前缀 `Warning: ` 由调用方加）。
fn push_no_models_notice(state: &mut pi_tui::TuiState, agent_dir: &std::path::Path) {
    // ref `core/auth-guidance.ts:8-20` 的 `formatNoModelsAvailableMessage()` 是**一条**
    // 多行消息（`… See:\n  providers.md\n  models.md`），TS 侧只产生一个块 ⇒ 只跟一个空行。
    let docs = docs_dir(agent_dir);
    let text = format!(
        "Warning: No models available. Use /login to log into a provider via OAuth or API key. See:\n  {}\n  {}",
        docs.join("providers.md").display(),
        docs.join("models.md").display()
    );
    state.transcript.push(pi_tui::TranscriptItem::Notice(text));
}

/// 文档目录（ref `config.ts:445-447`：`getPackageDir()/docs`）。
///
/// pi-rs 是**单二进制**，没有安装包目录，所以按下面顺序回落：
/// 1. `PI_DOCS_DIR`（显式配置）；
/// 2. 可执行文件旁的 `docs/`（自解压/绿色部署时可用）；
/// 3. 公开仓库的 docs 目录（本仓库不随二进制分发 docs 页面，见 LIMITATIONS.md）。
fn docs_dir(agent_dir: &std::path::Path) -> std::path::PathBuf {
    if let Some(dir) = std::env::var_os("PI_DOCS_DIR") {
        return std::path::PathBuf::from(dir);
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            let candidate = parent.join("docs");
            if candidate.is_dir() {
                return candidate;
            }
        }
    }
    let _ = agent_dir;
    std::path::PathBuf::from("https://github.com/nivrrex/pi-rust/tree/main/docs")
}

fn restore_model_fallback(
    parsed: &Args,
    settings: &pi_cli::settings::Settings,
    paths: &pi_cli::runtime::Paths,
    models_config: &pi_ai::config::ModelsConfig,
    catalog: Option<&pi_ai::config::BuiltInCatalog>,
    state: &mut pi_tui::TuiState,
    restored: (&str, &str),
) -> Option<(String, String, pi_ai::config::ResolvedModel)> {
    let mut message = format!("Could not restore model {}/{}", restored.0, restored.1);
    let Ok((fallback_provider, fallback_model)) = resolve_startup_model(parsed, settings, paths)
    else {
        push_tui_warning(message);
        state.model = "unknown".to_string();
        push_no_models_notice(state, &paths.agent_dir);
        return None;
    };
    let Ok(resolved) =
        models_config.resolve_with_catalog(&fallback_provider, &fallback_model, catalog)
    else {
        push_tui_warning(message);
        state.model = "unknown".to_string();
        push_no_models_notice(state, &paths.agent_dir);
        return None;
    };
    if !pi_cli::runtime::provider_has_configured_auth(&resolved, parsed.api_key.clone()) {
        push_tui_warning(message);
        state.model = "unknown".to_string();
        push_no_models_notice(state, &paths.agent_dir);
        return None;
    }
    message.push_str(&format!(". Using {fallback_provider}/{fallback_model}"));
    push_tui_warning(message);
    state.model = fallback_model.clone();
    Some((fallback_provider, fallback_model, resolved))
}

fn build_tui_agent_parts(
    parsed: &Args,
    paths: &pi_cli::runtime::Paths,
    cwd: &std::path::Path,
    state: &mut pi_tui::TuiState,
) -> Result<Option<std::sync::Arc<pi_cli::tui::AgentParts>>, ExitCode> {
    pi_cli::stages::mark("tui_parts_begin");
    let settings = load_settings(paths)?;
    pi_cli::stages::mark("settings_loaded");
    // F20：把 settings.json 的 `shellPath` 交给 bash 工具（ref `settings-manager.ts:1010`）。
    pi_core::tools::shell_resolve::set_shell_path(settings.shell_path.as_deref());
    pi_core::tools::shell_resolve::set_shell_command_prefix(
        settings.shell_command_prefix.as_deref(),
    );
    // F45/T3：**恢复会话时优先用会话里记录的模型**。ref `core/session-manager.ts:418-434`
    // 的 `getSessionContextSettings()`：沿分支取**最后一个** `model_change`，或最后一条
    // assistant 消息的 `message.provider/model`（两者取更晚者）。
    // 此前 pi-rs 的恢复分支完全不读它 ⇒ 底栏右侧退回 settings 的模型（真机 `no-model`/
    // 错误模型），而 `getContextUsage()` 依赖 `state.model.contextWindow`，占比也随之变 0.0%。
    // F56/D：`resumed_path` / `resumed_file` **提前到这里**并只读一次。
    // 后面所有需要会话内容的地方（模型恢复、档位、用量、转录、压缩计数）都复用这一份，
    // 不再各自 `SessionFile::read`（那是 116 MB × N 次全量解析；ref 只建一个
    // `SessionManager`，见 `sdk.ts:176-190`）。
    let resumed_path = if let Some(explicit) = parsed.session.as_deref() {
        Some(std::path::PathBuf::from(explicit))
    } else if parsed.continue_session || parsed.resume {
        pi_cli::session_writer::newest_session_file(
            &paths.session_dir,
            continue_cwd_filter(paths, cwd),
        )
    } else {
        None
    };
    let resumed_file = resumed_path
        .as_ref()
        .and_then(|path| pi_core::session_io::SessionFile::read(path).ok());
    pi_cli::stages::mark("session_parsed");

    let resumed_model: Option<(String, String)> = resumed_file.as_ref().and_then(|file| {
        let mut found: Option<(String, String)> = None;
        for entry in &file.entries {
            match entry {
                pi_core::session::SessionEntry::ModelChange {
                    provider, model_id, ..
                } => {
                    found = Some((provider.clone(), model_id.clone()));
                }
                pi_core::session::SessionEntry::Message {
                    message: pi_ai::message::Message::Assistant(assistant),
                    ..
                } => {
                    found = Some((assistant.provider.clone(), assistant.model.clone()));
                }
                pi_core::session::SessionEntry::Message { .. } => {}
                _other => {}
            }
        }
        found
    });
    // **`models.json` 的解析/加载错误必须在解析模型之前报**。
    //
    // 此前这段在 `resolve_startup_model` **之后**：一旦解析不出模型（坏文件必然如此），
    // 下面立刻 `return Ok(None)` 进"无模型"分支，那句 `Failed to parse models.json`
    // **永远走不到** ⇒ 用户看到的是"没有可用模型"，而真正的原因（文件坏了）一个字都没有。
    // 实测：`models.json` 写成 `{ broken json`，TUI 与 `-p` 都只报 No models。
    {
        let loaded = pi_cli::settings::load_models_config(&paths.agent_dir);
        if let Some(error) = &loaded.error {
            warn_models(error);
        }
    }
    let resumed_from_session = resumed_model.is_some();
    let (mut provider_name, mut model_id) = match resumed_model
        .map(Ok)
        .unwrap_or_else(|| resolve_startup_model(parsed, &settings, paths))
    {
        Ok(pair) => pair,
        Err(error) => {
            // ref 允许 `model === undefined` 进入交互模式（footer 显示 `no-model`），
            // 由用户在里面 `/login` 或 `/model` 补齐；这里**不再直接退出**，也**不打印
            // 额外 stderr**（TS 只把提示写进转录区，见 A-b 对拍）。
            state.model = "unknown".to_string();
            // ref `core/auth-guidance.ts:16-20`：`No models available. Use /login …`
            let _ = error;
            push_no_models_notice(state, &paths.agent_dir);
            // **无模型路径也要把启动期配置诊断搬出来**：这条 `return` 早于下面的
            // `AgentParts` 构造，而 `models.json`/`auth.json` 的错误正是在
            // `build_provider` 这段里入队的 ⇒ 不在这里搬，它们永远没有显示的机会
            // （`tui::run` 在 `parts` 为 `None` 时保留 `state.startup_warnings`）。
            if let Ok(mut list) = pi_cli::settings::startup_config_diagnostics().lock() {
                state.startup_warnings.extend(list.drain(..));
            }
            return Ok(None);
        }
    };
    let initial_provider = provider_name.clone();
    let initial_model = model_id.clone();
    let models_path = paths.agent_dir.join("models.json");
    // 没有 models.json 时按空配置处理（模型从内置目录解析）。
    // **错误已在上面解析模型之前报过**（这里的第二次读取只取 config）。
    let loaded_models = pi_cli::settings::load_models_config(&paths.agent_dir);
    let models_config = loaded_models.config;
    let _ = &models_path;
    // P7-6am/M：rpc 路径同样使用内置目录补齐。
    let catalog = load_builtin_catalog(&paths.agent_dir);
    let mut resolved = match models_config.resolve_with_catalog(
        provider_name.as_str(),
        model_id.as_str(),
        catalog.as_deref(),
    ) {
        Ok(resolved) => resolved,
        Err(_) => {
            // F233：会话里记录的 provider/模型已不存在时，按 ref `sdk.ts:200-224`
            // 的真实流程走（`model-resolver.ts` 的 `restoreModelFromSession` 是死代码）：
            // 记 `Could not restore model <p>/<m>`，回落到 findInitialModel。
            let Some((fallback_provider, fallback_model, fallback_resolved)) =
                restore_model_fallback(
                    parsed,
                    &settings,
                    paths,
                    &models_config,
                    catalog.as_deref(),
                    state,
                    (&initial_provider, &initial_model),
                )
            else {
                return Ok(None);
            };
            provider_name = fallback_provider;
            model_id = fallback_model;
            fallback_resolved
        }
    };
    // ref `sdk.ts:200-206`：会话里能解析出模型定义还不够，还必须 `hasConfiguredAuth(provider)`；
    // 像内置目录里的 `xiaomi-token-plan-cn` 这种没有任何 auth.json/env/models.json 凭据的
    // provider，应视作恢复失败并回落，而不是进入 build_provider 报 API key 错误。
    if resumed_from_session
        && provider_name == initial_provider
        && model_id == initial_model
        && !pi_cli::runtime::provider_has_configured_auth(&resolved, parsed.api_key.clone())
    {
        let Some((fallback_provider, fallback_model, fallback_resolved)) = restore_model_fallback(
            parsed,
            &settings,
            paths,
            &models_config,
            catalog.as_deref(),
            state,
            (&initial_provider, &initial_model),
        ) else {
            return Ok(None);
        };
        provider_name = fallback_provider;
        model_id = fallback_model;
        resolved = fallback_resolved;
    }
    // 图片管线的模型级限制（F300）：TUI 启动解析出的模型。
    pi_cli::runtime::apply_image_limits(&resolved);
    let provider = match pi_cli::runtime::build_provider(&resolved, parsed.api_key.clone()) {
        Ok(provider) => provider,
        Err(error) => {
            eprintln!("pi-rs: {error}");
            // 没有可用凭据：ref 的交互模式允许 model 为空、由用户 `/login` 补齐，
            // 因此这里**不退出**，进 TUI 并把报错作为状态行显示。
            state.model = "unknown".to_string();
            let _ = error;
            push_no_models_notice(state, &paths.agent_dir);
            return Ok(None);
        }
    };
    pi_cli::stages::mark("messages_built");
    let (sections, system_text, tui_skills, _templates) =
        assemble_system_prompt(parsed, cwd, &paths.agent_dir);
    pi_cli::stages::mark("prompt_built");
    // F29/S4d：**在扩展宿主派发 `session_start` 之前**把 `ctx.getContextUsage()` 的初值填上
    // （ref `types.ts:294-300`、`footer.ts:111-113`：`contextWindow = usage?.contextWindow ??
    // model.contextWindow ?? 0`、`percent = usage?.percent ?? 0`）。否则扩展读到 undefined，
    // 自己拼出 `?/0 (auto)`（真机 ② 的底栏现象）。tokens 用 system 提示的估算，与 ref 的
    // `estimateContextTokens` 在"还没有 assistant usage"时的口径一致。
    // F30/S1：TS 实测 `session_start` 时为 `{tokens: 0, window, percent: 0}`——会话投影里还没有
    // 消息（ref `agent-session.ts:3858-3904` 的 `estimateProjectedContextTokens` 此时为空）。
    // 关键是 window 已知、percent 不是 null（null 会让扩展显示 `?/0`）。每轮结束由 sink 刷新。
    if resolved.context_window > 0 {
        pi_cli::ext_tools::update_ctx_usage(Some(0), resolved.context_window, Some(0.0));
    }
    // 启动屏 `[Skills]` 段（ref `interactive-mode.ts:1793-1797`）：名字已按 ref 的 compact list 排序。
    if !tui_skills.is_empty() {
        let mut names: Vec<String> = tui_skills.iter().map(|skill| skill.name.clone()).collect();
        names.sort();
        // 直接写 state：此刻扩展宿主（UI_TX）可能还没起来，走事件会丢。
        state.skill_labels = names;
    }
    // 无 usage 时 footer 百分比用系统消息的 token 估算（见 `tui.rs` 的 `TuiEventSink`）。
    //
    // **必须按 TS 会话里 system 条目的形态构造**：`content` 为空串，正文放在 `sections`/`toolsAdded`
    // （ref `compaction.ts:320-336` 的 `estimateTokens` 对 system 分支正是把 `sections` 与 `toolsAdded`
    // 各自的长度计入；只算 `content` 会显著偏小 —— 实测 T05 曾因此得 0.5% 而 golden 是 1.1%）。
    // TUI 会话落盘（W4 会话层）：与 print 路径同一批调用（`SessionWriter::create` + `append_system_message`）。
    // `--continue/-c` / `--resume`：**续写最近一个会话**（而不是新建），并把历史消息读出来
    // （ref `sdk.ts` 的 continue 语义；此前 TUI 路径忽略这两个开关，导致续写会话是空屏、`/tree` 无历史）。
    pi_cli::stages::mark("session_found");
    // F49/Y1：恢复渲染只取 **`buildContextEntries`** 的结果，不是文件里的全部条目。
    // ref `core/session-manager.ts:476-509`：从最后一条 `compaction` 起（含其
    // `firstKeptEntryId` 之后保留的条目、以及 compaction 之后的全部条目）。
    // `renderInitialMessages()`（`interactive-mode.ts:4056-4062`）渲染的正是它 ⇒ 压缩前的
    // 历史既不在上下文里、也不该出现在屏幕上。
    // 旧实现直接用 `file.entries` 的全部 message：一个压缩过 23 次、95 MB 的会话要渲染
    // 56k 条、50 万行、写出 50 MB（真机实测首帧 47 秒；TS 同会话只 1.8 MB、3 秒）。
    pi_cli::stages::mark("session_read");
    // 用**投影**口径（`projected_messages`）而不是裸 message 列表：
    // ref `sessionEntryToContextMessages`（`session-manager.ts:458-465`）会把
    // `compaction` 与 `branch_summary` 条目各自转成一条
    // `CompactionSummary` / `BranchSummary` 消息送进上下文。此前用
    // `context_messages`（只取 message 条目）⇒ 恢复会话后的请求体里**缺压缩摘要与
    // 分支摘要**，与 TS 实际发出的上下文不一致（F61 双向互通比对发现：
    // 同一份会话 TS 的上下文 7 条、pi-rs 5 条，少了 `compaction:` 与 `branch_summary:` 两条）。
    // 启动恢复：一次轻量投影同时得到上下文消息、思考档位与"压缩后是否有可用 usage"；
    // 不再分别 build_session_projection / build_session_path 克隆整条分支（50MB 会话下
    // 会重复复制工具结果文本数倍，启动多花数百 ms 与数百 MB 内存）。
    let (initial_messages, post_compaction_has_usage, session_thinking_level) =
        match resumed_file.as_ref() {
            Some(file) => match pi_core::agent::projection::build_session_resume_snapshot(
                &file.entries,
                pi_core::agent::projection::LeafSelector::Unspecified,
            ) {
                Ok(snapshot) => (
                    snapshot.messages,
                    snapshot.post_compaction_has_usage,
                    snapshot
                        .has_thinking_entry
                        .then_some(snapshot.thinking_level),
                ),
                Err(_) => (Vec::new(), true, None),
            },
            None => (Vec::new(), true, None),
        };
    // F47/W2：恢复会话时扩展可见的 `ctx.getContextUsage()` 必须来自**会话历史**。
    // 最近一次压缩之后没有可用助手 usage ⇒ 未知；否则取最后一条可用 assistant 的 usage。
    let resumed_context_tokens: Option<u64> = if !post_compaction_has_usage {
        None
    } else {
        resumed_file.as_ref().and_then(|file| {
            file.entries.iter().rev().find_map(|entry| match entry {
                pi_core::session::SessionEntry::Message {
                    message: pi_ai::message::Message::Assistant(assistant),
                    ..
                } => {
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
        })
    };
    let initial_thinking_level: Option<String> = session_thinking_level.or_else(|| {
        // ref `sdk.ts:230-254` 的取值顺序：会话里的 `thinking_level_change` →
        // 每模型覆盖（`modelThinkingLevels["provider/modelId"]`）→
        // `settings.defaultThinkingLevel` → `DEFAULT_THINKING_LEVEL`。
        let per_model = settings
            .model_thinking_levels
            .as_ref()
            .and_then(|map| map.get(&format!("{provider_name}/{model_id}")).cloned());
        per_model.or_else(|| settings.default_thinking_level.clone())
    });
    pi_cli::stages::mark("pre_writer");
    // **全部可用模型**（不受 `enabledModels` 限制）：`/scoped-models` 面板的可操作对象。
    // 与上面 `available_models` 的"无 scope"分支同一套来源（`collect_models`）。
    // 每个模型的 `reasoning` 从同一次 `collect_models` 结果里查表，不能对每个
    // ModelChoice 再调 `model_is_reasoning`：那会重复读 models.json/目录，
    // 模型多时把 `-c` 启动拖到十几秒（实测 28 个模型 × 4 次调用）。
    let mut model_reasoning: std::collections::HashMap<(String, String), bool> =
        std::collections::HashMap::new();
    let all_available_models: Vec<pi_cli::tui::ModelChoice> = {
        let models_json_text = std::fs::read_to_string(paths.agent_dir.join("models.json")).ok();
        let authenticated = pi_cli::list_models::authenticated_providers(
            &paths.agent_dir,
            models_json_text.as_deref(),
        );
        let rows = pi_cli::list_models::collect_models(
            models_json_text.as_deref(),
            catalog.as_deref(),
            &authenticated,
        );
        for row in &rows {
            model_reasoning.insert((row.provider.clone(), row.id.clone()), row.reasoning);
        }
        let mut all = pi_cli::list_models::to_model_choices(&rows);
        if all.is_empty() {
            all.push(pi_cli::tui::ModelChoice {
                provider: provider_name.to_string(),
                id: resolved.model_id.clone(),
                name: resolved.model_id.clone(),
            });
        }
        all
    };
    // `session_start` 在 `default_tools` 里就会派发，早于下面 `scoped_models` 的构造。
    // 因此先把可用模型快照下发一次；`scopedModels` 此时按 `enabledModels` 近似过滤，
    // 稍后拿到真实 scope 后再覆盖一次。否则 `pi-remote-control` 在 `session_start`
    // 读 `ctx.modelRegistry` 只能看到空列表。
    {
        let scoped_ids: Vec<String> = settings.enabled_models.clone().unwrap_or_default();
        let available_json: Vec<serde_json::Value> = all_available_models
            .iter()
            .map(|choice| {
                serde_json::json!({
                    "id": choice.id,
                    "provider": choice.provider,
                    "name": choice.name,
                    "reasoning": model_reasoning
                        .get(&(choice.provider.clone(), choice.id.clone()))
                        .copied()
                        .unwrap_or(false),
                })
            })
            .collect();
        let scoped_json: Vec<serde_json::Value> = if scoped_ids.is_empty() {
            Vec::new()
        } else {
            all_available_models
                .iter()
                .filter(|choice| {
                    scoped_ids
                        .iter()
                        .any(|id| id == &format!("{}/{}", choice.provider, choice.id))
                })
                .map(|choice| {
                    serde_json::json!({
                        "model": {
                            "id": choice.id,
                            "provider": choice.provider,
                            "name": choice.name,
                            "reasoning": model_reasoning
                        .get(&(choice.provider.clone(), choice.id.clone()))
                        .copied()
                        .unwrap_or(false),
                        }
                    })
                })
                .collect()
        };
        pi_cli::ext_tools::set_ctx_models(&available_json, &scoped_json);
    }
    let writer = if parsed.no_session {
        None
    } else if let Some(path) = resumed_path.as_ref() {
        pi_cli::stages::mark("writer_open_begin");
        match pi_cli::session_writer::SessionWriter::open(path) {
            Ok(mut writer) => {
                pi_cli::stages::mark("writer_open_done");
                // F11：TUI 续写入口。
                writer.set_chain(pi_cli::ext_tools::session_chain());
                writer.sync_ctx_identity();
                pi_cli::ext_tools::set_session_id(writer.session_id());
                // F46/U2：**恢复分支也必须把模型写进扩展 ctx**。此前只有「新建会话」分支调用
                // `set_ctx_model_object`，`-c`/`--session` 走的是这里 ⇒ 扩展读到的 `ctx.model`
                // 一直是 null ⇒ 扩展页脚显示 `no-model`、拿不到 `contextWindow` 而算成 `0.0%`
                // （ref `pi-ai-summary/src/footer-cny.ts:274/342`：
                //  `(ctx.model as any)?.contextWindow ?? 0`、`model?.id || "no-model"`）。
                // 原生页脚的模型名走 `state.model`，所以真机上**只有扩展页脚**表现为 no-model。
                pi_cli::ext_tools::set_ctx_model_object(
                    &model_id,
                    &provider_name,
                    resolved.reasoning,
                    resolved.context_window,
                );
                // F47/W2：**用量与 provider 计数同样要在恢复分支补齐**（新建会话分支早已设过）。
                // 缺 usage ⇒ 扩展页脚 `0.0%/197k`；缺 providerCount ⇒ 右侧缺 `(provider)` 前缀
                // （ref `footer.ts:193-200`、`interactive-mode.ts:5091-5099` 的
                // `uniqueProviders.size`）。
                if resolved.context_window > 0 {
                    match resumed_context_tokens {
                        Some(tokens) => {
                            let percent = tokens as f64 / resolved.context_window as f64 * 100.0;
                            pi_cli::ext_tools::update_ctx_usage(
                                Some(tokens),
                                resolved.context_window,
                                Some(percent),
                            );
                        }
                        // 用量**未知**（压缩后还没等到新的助手响应，ref
                        // `agent-session.ts:3887-3889`）⇒ 传 `None` 而不是 `Some(0)`：
                        // 页脚显示 `?/<window>`，扩展读到 `ctx.usage.tokens === null`。
                        // 写 0 会让用户以为上下文被清空了。
                        None => {
                            pi_cli::ext_tools::update_ctx_usage(None, resolved.context_window, None)
                        }
                    }
                }
                // F56/G2：**恢复分支也要把 `ctx.thinkingLevel` 写进 ctx**。
                //
                // 顺序与新建分支一致（必须在 `default_tools` → `HOST.get_or_init` 之前写，
                // 由那里的 `push_ctx()` 一起带过去；迟于它则 `push_ctx` 找不到宿主而丢弃）。
                //
                // ref `types.ts:325-334`：`ctx.thinkingLevel` 是**当前值**；扩展页脚直接读它
                // （`pi-ai-summary/src/footer-cny.ts:357-359`：
                //  `const thinkingLevel = (ctx as any).thinkingLevel || "off";`
                //  ⇒ 读不到就渲染成 ` • thinking off`）。
                // 新建分支一直有这一行，`-c`/`--session`/`-r` 漏了 ⇒ 真机上
                // "会话里是 high、pi 显示 high、pi-rs 显示 thinking off"。
                if let Some(level) = initial_thinking_level
                    .clone()
                    .or_else(|| settings.default_thinking_level.clone())
                {
                    pi_cli::ext_tools::update_ctx_model(None, Some(level.as_str()));
                }
                pi_cli::ext_tools::set_ctx_available_providers(models_config.providers.len());
                // F44/S2：恢复路径**不写 system 条目** ⇒ `append_system_message` 里那次
                // `flush_pending_session_start()` 永远不执行，扩展收不到 `session_start`。
                // 结果是 `-c` 后 `[Extensions]` 段与 Todo 部件都缺失（真机现象；
                // `pi-handoff-gate` 正是在 `session_start` 里 `reconstructTodo` + `setWidget`）。
                // 这里显式 flush（幂等）：宿主已在 `default_tools` 里启动，只差派发。
                pi_cli::stages::mark("flush_start_begin");
                pi_cli::ext_tools::flush_pending_session_start();
                pi_cli::stages::mark("flush_start_done");
                Some(std::sync::Arc::new(std::sync::Mutex::new(writer)))
            }
            Err(error) => {
                eprintln!("pi-rs: 续写会话失败：{error}");
                None
            }
        }
    } else {
        let thinking_level = pi_cli::thinking_selector::resolve_thinking_level_with_map(
            None,
            None,
            settings
                .model_thinking_levels
                .as_ref()
                .and_then(|map| map.get(&format!("{provider_name}/{model_id}")))
                .map(String::as_str),
            settings.default_thinking_level.as_deref(),
            resolved.reasoning,
            resolved.thinking_level_map.as_ref(),
        )
        .level;
        // `ctx.model` 必须在**扩展宿主启动前**是 Model 对象（ref `types.ts:327`）：
        // 扩展在 `session_start` 里读 `ctx.model?.id` 做页脚（实测 pi-ai-summary）。
        pi_cli::ext_tools::set_ctx_model_object(
            &resolved.model_id,
            &resolved.provider_name,
            resolved.reasoning,
            resolved.context_window,
        );
        // 初始思考档位：扩展在 `session_start` 里就把页脚渲染成静态行（本实现尚未做每帧重渲），
        // 所以档位必须在**宿主启动前**进 ctx，否则页脚永远是 `thinking off`。
        // 完整链：每模型覆盖 → settings 默认 → 内置缺省，再按模型能力 clamp。
        let initial_level = pi_cli::thinking_selector::resolve_thinking_level_with_map(
            None,
            None,
            settings
                .model_thinking_levels
                .as_ref()
                .and_then(|map| map.get(&format!("{provider_name}/{model_id}")))
                .map(String::as_str),
            settings.default_thinking_level.as_deref(),
            resolved.reasoning,
            resolved.thinking_level_map.as_ref(),
        )
        .level;
        pi_cli::ext_tools::update_ctx_model(None, Some(initial_level.as_str()));
        // 可用 provider 数（页脚右侧是否加 `(provider)` 前缀，ref `footer.ts:193-200`）。
        // **只数有凭据的 provider**（ref `interactive-mode.ts:5091-5099` 取可用模型快照的
        // provider 去重数，见 `runtime::available_provider_count`）。
        pi_cli::ext_tools::set_ctx_available_providers(pi_cli::runtime::available_provider_count(
            &models_config,
            &paths.agent_dir,
        ));

        // F26/S0：**必须先建 writer 并登记路径，再调用 `default_tools`**——后者会启动扩展宿主并
        // 派发 `session_start`，扩展在这个事件里 `appendEntry` 时若路径未登记，sink 会阻塞等 10s，
        // 退出时再被 join 超时打成"会话写入超时"（真机 ⑤⑥）。
        match pi_cli::session_writer::SessionWriter::create_with_id(
            &paths.session_dir,
            cwd,
            provider_name.as_str(),
            resolved.model_id.as_str(),
            &thinking_level,
            parsed.session_id.as_deref(),
        ) {
            Ok(mut writer) => {
                writer.set_chain(pi_cli::ext_tools::session_chain());
                writer.sync_ctx_identity();
                pi_cli::ext_tools::set_session_id(writer.session_id());
                let tools = pi_cli::print_mode::default_tools(parsed);
                let tools_added = pi_core::agent::tools_added_json(&tools);
                let tools_added_raw = pi_core::agent::tools_added_raw(&tools);
                // **TUI 入口也要登记会话路径**（F10 真机证据）：扩展的 `pi.appendEntry` 走
                // `set_session_file` 这个槽位；此前只有 print 路径登记，TUI 下 sink 线程永远等不到
                // 路径（10s 超时后丢弃），`pi-handoff-gate` 的 todo 条目因此**从未**写进会话。
                match writer.append_system_message(&sections, &tools_added, &tools_added_raw) {
                    Ok(()) => Some(std::sync::Arc::new(std::sync::Mutex::new(writer))),
                    Err(error) => {
                        eprintln!("pi-rs: 写 system 消息失败：{error}");
                        Some(std::sync::Arc::new(std::sync::Mutex::new(writer)))
                    }
                }
            }
            Err(error) => {
                eprintln!("pi-rs: 建会话失败：{error}");
                None
            }
        }
    };
    let system_message = {
        pi_cli::stages::mark("default_tools_second_begin");
        let tools_for_sections = pi_cli::print_mode::default_tools(parsed);
        pi_cli::stages::mark("tools_ready");
        let tools_added_for_sections = pi_core::agent::tools_added_json(&tools_for_sections);
        let mut sections_map = serde_json::Map::new();
        for (name, body) in &sections {
            sections_map.insert(name.clone(), serde_json::Value::String(body.clone()));
        }
        let mut extra = serde_json::Map::new();
        extra.insert(
            "sections".to_string(),
            serde_json::Value::Object(sections_map),
        );
        if !tools_added_for_sections.is_empty() {
            extra.insert(
                "toolsAdded".to_string(),
                serde_json::Value::Array(tools_added_for_sections),
            );
        }
        pi_ai::message::Message::System {
            content: pi_ai::UserContent::Text(String::new()),
            timestamp: 0,
            extra,
        }
    };
    state.model = resolved.model_id.clone();

    // P7-7f M：该 provider 下的可选模型（`models.json` 顺序）与当前模型状态。
    // 可切换模型列表：**跨 provider**。ref 用 `settings.enabledModels`（形如
    // `provider/modelId`；模型 id 自身可能含 `/` ⇒ 按**第一个** `/` 切分）。
    // 没有该设置时回落到"当前 provider 下的全部模型"。
    // `-c`/`/resume`：从会话里取**最后一个** `thinking_level_change` 的档位（ref 的
    // `sessionManager` 读回 `thinkingLevel`）。
    // F56/G2-3：把来源链记下来（`PI_TEST_THINKING_TRACE`，未设置时无任何行为差异）。
    {
        let (source, raw) = if resumed_path.is_some() {
            match initial_thinking_level.as_deref() {
                Some(level) => ("session_path", Some(level)),
                None => ("settings", settings.default_thinking_level.as_deref()),
            }
        } else {
            ("settings", settings.default_thinking_level.as_deref())
        };
        pi_cli::stages::trace_thinking(
            source,
            raw,
            initial_thinking_level.as_deref().unwrap_or("<none>"),
            &format!(
                "provider={provider_name} model={model_id} reasoning={} resumed={}",
                resolved.reasoning,
                resumed_path.is_some()
            ),
        );
    }
    // **不要在这里 drain 诊断队列**：本函数在 `build_tui_agent_parts` **之前**跑，
    // 那时队列里还没有 `models.json`/恢复失败那些错误；在这里取走会让后面
    // （TUI 主入口那次 drain）拿到空队列——实测把 `Could not restore model`
    // 整条吃掉，`p9_f65_session_history` 立刻红。队列统一在 TUI 入口搬。
    let mut startup_warnings: Vec<String> = Vec::new();
    let available_models: Vec<pi_cli::tui::ModelChoice> = {
        let enabled: Vec<pi_cli::tui::ModelChoice> = settings
            .enabled_models
            .clone()
            .unwrap_or_default()
            .iter()
            .filter_map(|entry| entry.split_once('/'))
            .map(|(provider, model)| pi_cli::tui::ModelChoice {
                provider: provider.to_string(),
                id: model.to_string(),
                // `enabledModels` 里写的是裸 id，没有显示名；用 id 顶替。
                name: model.to_string(),
            })
            .collect();
        if !enabled.is_empty() {
            // ref `core/model-resolver.ts:282-382`：启动时把 `enabledModels` 解析成
            // scope，**匹配不到的项被丢弃并打 Warning**（`No models match pattern "<p>"`），
            // 而不是留到运行时再跳过。这里做同样的过滤 + 告警。
            // scope 里的一条 `provider/model` 可能来自内置目录（用户常见写法：只写
            // `openrouter/free` 而不在 models.json 里声明该 provider）。此前 `known` 只取
            // models.json，目录里的条目匹配不上就被当"无效项"丢掉 —— 真机上表现为
            // `Model scope:` 有 openrouter/free，但 `/model` 里一个 openrouter 模型都没有。
            // "可用"的 provider：`models.json` 里给了 `apiKey`，或 `auth.json` 里有凭据。
            // ref 的 scope 是拿"运行时 registry 的可用快照"去匹配的（`model-resolver.ts:282-382`），
            // 没凭据的 provider 的模型不在快照里 ⇒ 匹配不上、丢弃并告警
            // （真实配置实测：`command-code/*`、`opencode-go/*` 无凭据，TS 打两条
            //  `No models match pattern`，我们却把它们塞进 `Model scope:`）。
            let auth_text =
                std::fs::read_to_string(paths.agent_dir.join("auth.json")).unwrap_or_default();
            let credentialed: std::collections::BTreeSet<String> = models_config
                .providers
                .iter()
                .filter(|(name, provider)| {
                    provider
                        .get("apiKey")
                        .and_then(|value| value.as_str())
                        .is_some_and(|key| !key.trim().is_empty())
                        || pi_cli::runtime::auth_json_api_key(&auth_text, name).is_some()
                })
                .map(|(name, _)| name.clone())
                .collect();
            let mut known: std::collections::BTreeSet<(String, String)> = models_config
                .providers
                .iter()
                .filter(|(provider, _other)| credentialed.contains(*provider))
                .flat_map(|(provider, value)| {
                    value
                        .get("models")
                        .and_then(|models| models.as_array())
                        .map(|models| {
                            models
                                .iter()
                                .filter_map(|model| model.get("id").and_then(|id| id.as_str()))
                                .map(|id| (provider.clone(), id.to_string()))
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or_default()
                })
                .collect();
            if let Some(catalog) = catalog.as_deref() {
                for (provider, model) in catalog.entries() {
                    if credentialed.contains(provider) {
                        known.insert((provider.to_string(), model.id.clone()));
                    }
                }
            }
            let (kept, warnings) = filter_available_models(&enabled, &known);
            // TUI 里这些告警要显示在转录区（ref `showWarning`），不能只写 stderr。
            startup_warnings.extend(warnings);
            kept
        } else {
            // ref 的 `/model` 列表来自运行时 registry：`models.json` 里配置的 provider +
            // **已认证 provider 的内置目录模型**。此前只取"当前 provider 在 models.json 里的模型"，
            // 于是 `/login` 登录一个没写进 models.json 的 provider 后，`/model` 里看不到任何模型
            // （真机：登录 openrouter 后只剩 mock-model）。
            let models_json_text =
                std::fs::read_to_string(paths.agent_dir.join("models.json")).ok();
            let authenticated = pi_cli::list_models::authenticated_providers(
                &paths.agent_dir,
                models_json_text.as_deref(),
            );
            let rows = pi_cli::list_models::collect_models(
                models_json_text.as_deref(),
                catalog.as_deref(),
                &authenticated,
            );
            let mut fallback = pi_cli::list_models::to_model_choices(&rows);
            if fallback.is_empty() {
                fallback.push(pi_cli::tui::ModelChoice {
                    provider: provider_name.to_string(),
                    id: resolved.model_id.clone(),
                    name: resolved.model_id.clone(),
                });
            }
            fallback
        }
    };
    // `enabledModels` 是否配置（ref 的 `scopedModels.length > 0`）：页脚的 `(provider)` 前缀
    // 与 `/model` 候选都按它切换口径，所以先算一次、两处共用。
    let scoped_models_configured = settings
        .enabled_models
        .as_ref()
        .is_some_and(|models| !models.is_empty());
    let scoped_provider_names: Vec<String> = available_models
        .iter()
        .map(|choice| choice.provider.clone())
        .collect();
    // 压缩用的思考档位：与会话当前档位一致（ref 的 `getCompactionSettings(model)` 之后
    // 摘要请求带的是**当前**档位）。`initial_thinking_level` 下面要移进 `AgentParts`，
    // 所以先在这里取一份。
    let compaction_thinking_level = initial_thinking_level.clone();
    // 面板改动即时生效的共享槽；初始值由是否配置 `enabledModels` 决定
    // （未配置 = `None` = 全部启用，ref `scoped-models-selector.ts:33-35`）。
    let scoped_models = std::sync::Arc::new(std::sync::Mutex::new(if scoped_models_configured {
        Some(
            available_models
                .iter()
                .map(|choice| format!("{}/{}", choice.provider, choice.id))
                .collect::<Vec<_>>(),
        )
    } else {
        None
    }));
    // 扩展的 `ctx.modelRegistry` / `ctx.scopedModels`：`pi-remote-control`
    // 的远程模型列表/切换直接读这两个字段。模型对象至少带 id/provider/name；
    // 与 ref 的 `Model` 一样，scope 未配置时 `scopedModels` 为空数组。
    {
        let scoped_ids: Vec<String> = scoped_models
            .lock()
            .ok()
            .and_then(|guard| guard.clone())
            .unwrap_or_default();
        let available_json: Vec<serde_json::Value> = all_available_models
            .iter()
            .map(|choice| {
                serde_json::json!({
                    "id": choice.id,
                    "provider": choice.provider,
                    "name": choice.name,
                    "reasoning": model_reasoning
                        .get(&(choice.provider.clone(), choice.id.clone()))
                        .copied()
                        .unwrap_or(false),
                })
            })
            .collect();
        let scoped_json: Vec<serde_json::Value> = if scoped_ids.is_empty() {
            Vec::new()
        } else {
            all_available_models
                .iter()
                .filter(|choice| {
                    scoped_ids
                        .iter()
                        .any(|id| id == &format!("{}/{}", choice.provider, choice.id))
                })
                .map(|choice| {
                    serde_json::json!({
                        "model": {
                            "id": choice.id,
                            "provider": choice.provider,
                            "name": choice.name,
                            "reasoning": model_reasoning
                        .get(&(choice.provider.clone(), choice.id.clone()))
                        .copied()
                        .unwrap_or(false),
                        }
                    })
                })
                .collect()
        };
        pi_cli::ext_tools::set_ctx_models(&available_json, &scoped_json);
    }
    pi_cli::stages::mark("tui_parts_done");
    // `@file` + 位置参数（ref `interactive-mode.ts:1164-1183`）：首条消息带 `@file` 文本与
    // 图片附件立即发出，其余位置参数逐条随后发出。
    let collected =
        pi_cli::file_args::collect_file_args(&parsed.file_args, cwd).map_err(|message| {
            eprintln!("Error: {message}");
            ExitCode::from(1)
        })?;
    let mut message_iter = parsed.messages.iter();
    let initial_prompt = {
        let first = message_iter.next().cloned().unwrap_or_default();
        let combined = format!("{}{first}", collected.text);
        (!combined.trim().is_empty()).then_some(combined)
    };
    let queued_prompts: Vec<String> = message_iter.cloned().collect();

    Ok(Some(std::sync::Arc::new(pi_cli::tui::AgentParts {
        initial_prompt,
        initial_images: collected.images,
        queued_prompts,
        skills: tui_skills.clone(),
        resumed_path,
        resumed_entries: resumed_file
            .as_ref()
            .map(|file| std::sync::Arc::new(file.entries.clone())),
        initial_messages,
        compaction_count: resumed_file
            .as_ref()
            .map(|file| {
                file.entries
                    .iter()
                    .filter(|entry| entry.kind() == "compaction")
                    .count()
            })
            .unwrap_or(0),
        startup_warnings: {
            // **把 `models.json` 的诊断并进来**。
            //
            // 注意用的是 `MODELS_DIAGNOSTICS` 而不是 `settings::pending_diagnostics()`：
            // 后者装的是 settings 诊断，**必须留在会话区**（F63 既有用例
            // `tui_shows_settings_diagnostics_in_the_transcript` 钉住了这一点），
            // 而 startup_warnings 渲染在帧**顶部**。两者的呈现位置不同，不能混一个队列。
            //
            // 此前 models 的错误只 `eprintln!` ⇒ TUI 里完全看不到：
            // `models.json` 少个括号的实测表现是只说"没有可用模型"。
            let mut merged = startup_warnings;
            if let Ok(mut list) = pi_cli::settings::startup_config_diagnostics().lock() {
                merged.extend(list.drain(..));
            }
            merged
        },
        agent_dir: paths.agent_dir.clone(),
        cwd: cwd.to_string_lossy().to_string(),
        branch_summary_reserve_tokens: settings.branch_summary_settings().0,
        session_dir: paths.session_dir.clone(),
        available_models,
        // 页脚 `(provider)` 前缀的 provider 数，口径照 ref `interactive-mode.ts:5092-5099`：
        // **有 `enabledModels` 范围时数该范围里的 provider**，否则数可用模型快照里的 provider。
        //
        // 此前一律数"有凭据的 provider"：真实配置里 `enabledModels` 只圈了 `ant-ling` 一个
        // provider，TS 因此不加 `(provider)` 前缀，我们却因为 `mw-auto` 也有凭据而多加了
        // `(ant-ling)`（真机 G1 对拍实测，两种页脚都受影响）。
        provider_names: {
            let auth_text =
                std::fs::read_to_string(paths.agent_dir.join("auth.json")).unwrap_or_default();
            // "可用"= provider 自身有 `apiKey`，或 `auth.json` 里有该 provider 的凭据。
            let credentialed: std::collections::BTreeSet<String> = models_config
                .providers
                .iter()
                .filter(|(name, provider)| {
                    provider
                        .get("apiKey")
                        .and_then(|value| value.as_str())
                        .is_some_and(|key| !key.trim().is_empty())
                        || pi_cli::runtime::auth_json_api_key(&auth_text, name).is_some()
                })
                .map(|(name, _)| name.clone())
                .collect();
            let mut names: Vec<String> = if scoped_models_configured {
                // 范围里的 provider 再与"有凭据"求交：ref 的 scopedModels 来自模型运行时
                // 的可用快照，没凭据的 provider 的模型根本进不了范围
                // （本例 `enabledModels` 里 command-code/opencode-go 在真实配置下没有凭据，
                // TS 因此只得 1 个 provider；我们若不过滤会多出 `(ant-ling)` 前缀）。
                scoped_provider_names
                    .iter()
                    .filter(|name| credentialed.contains(*name))
                    .cloned()
                    .collect()
            } else {
                credentialed.iter().cloned().collect()
            };
            names.sort();
            names.dedup();
            names
        },
        // `/login` 列表 = `models.json` ∪ 内置目录（ref 遍历运行时 registry）；
        // 与启动时写进 `TuiState` 的那份必须同源，否则 `parts` 存在时会把它覆盖成"只有 models.json"。
        login_providers: pi_cli::runtime::login_provider_ids(&paths.agent_dir),
        scoped_models_configured,
        initial_thinking_level,
        supports_thinking: resolved.reasoning,
        scoped_models,
        all_available_models,
        model_state: std::sync::Arc::new(std::sync::Mutex::new(pi_cli::tui::CurrentModelState {
            model_id: resolved.model_id.clone(),
            provider_name: provider_name.to_string(),
            provider: std::sync::Arc::clone(&provider),
            context_window: resolved.context_window,
            api: resolved.api.clone(),
            max_tokens: resolved.max_tokens,
            reasoning: resolved.reasoning,
            supports_images: resolved.input_supported.iter().any(|kind| kind == "image"),
            instruction_role: resolved.instruction_role(),
        })),
        provider,
        tools: collected_tools(parsed),
        config: pi_core::agent::LoopConfig {
            steering_mode: if settings.steering_mode() == "all" {
                pi_core::agent::DrainMode::All
            } else {
                pi_core::agent::DrainMode::OneAtATime
            },
            follow_up_mode: if settings.follow_up_mode() == "all" {
                pi_core::agent::DrainMode::All
            } else {
                pi_core::agent::DrainMode::OneAtATime
            },
            model: resolved.model_id.clone(),
            supports_images: resolved.input_supported.iter().any(|kind| kind == "image"),
            // `images.blockImages`（ref `settings-manager.ts:1320-1322`，默认 false）。
            block_images: settings
                .images
                .as_ref()
                .and_then(|images| images.block_images)
                .unwrap_or(false),
            api: resolved.api.clone(),
            provider: provider_name.to_string(),
            // `opencode`/`opencode-go` 每次请求都要 `x-opencode-session`（ref
            // `opencode-headers.ts`）。用闭包在**请求时**取：会话是惰性创建的，
            // 此刻未必已有 id。
            session_id: Some(std::sync::Arc::new(|| {
                Some(pi_cli::ext_tools::provider_session_id())
            })),
            session_file: Some(std::sync::Arc::new(pi_cli::ext_tools::session_file_path)),
            // F68：`ctx.getSystemPrompt()` 读的是这份（ref `types.ts:351-352`），
            // 扩展据此能看到当前生效的完整提示。
            system: {
                pi_cli::ext_tools::set_ctx_system_prompt(&system_text);
                Some(system_text)
            },
            system_sections: sections.iter().cloned().collect(),
            max_completion_tokens: resolved.max_tokens,
            instruction_role: resolved.instruction_role(),
            reasoning_model: resolved.reasoning,
            thinking_budgets: settings.thinking_budgets_for_request(),
            ..pi_core::agent::LoopConfig::default()
        },
        context_window: resolved.context_window,
        system_message,
        writer,
        // 手动 `/compact` 与自动压缩共用同一份配置（ref `agent-session.ts:2415`）。
        // `--no-session` 时没有会话文件可压，用一份默认值即可（命令会先检查 writer）。
        compaction: pi_cli::auto_compaction::CompactionConfig {
            settings: settings
                .resolved_compaction_settings(&resolved.provider_name, &resolved.model_id),
            context_window: resolved.context_window,
            model: resolved.model_id.clone(),
            model_provider: provider_name.to_string(),
            model_max_tokens: resolved.max_tokens,
            model_reasoning: resolved.reasoning,
            // F63/A 残留：这处一度仍是硬编码 `medium`（上轮替换时漏掉），
            // 于是 TUI 的压缩摘要请求不跟随 `defaultThinkingLevel`。
            // 现在与 print/rpc 一样走 ref `sdk.ts:230-254` 的完整链。
            thinking_level: Some(compaction_thinking_level.clone().unwrap_or_else(|| {
                pi_cli::thinking_selector::resolve_thinking_level_with_map(
                    None,
                    None,
                    settings
                        .model_thinking_levels
                        .as_ref()
                        .and_then(|map| map.get(&format!("{provider_name}/{model_id}")))
                        .map(String::as_str),
                    settings.default_thinking_level.as_deref(),
                    resolved.reasoning,
                    resolved.thinking_level_map.as_ref(),
                )
                .level
            })),
        },
    })))
}

/// `enabledModels` → 可切换模型 scope 的过滤（ref `core/model-resolver.ts:282-382`）。
///
/// 匹配不到 `models.json` 里实际存在的 `(provider, id)` 的项**丢弃**并返回告警文案
/// （调用方以 `Warning: ` 前缀打到 stderr，与 ref 的 `console.warn` 文案一致）。
/// 纯函数，便于单测：不读文件、不写 stderr。
fn filter_available_models(
    enabled: &[pi_cli::tui::ModelChoice],
    known: &std::collections::BTreeSet<(String, String)>,
) -> (Vec<pi_cli::tui::ModelChoice>, Vec<String>) {
    let mut kept: Vec<pi_cli::tui::ModelChoice> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    for choice in enabled {
        if known.contains(&(choice.provider.clone(), choice.id.clone())) {
            kept.push(choice.clone());
        } else {
            warnings.push(format!(
                "No models match pattern \"{}/{}\"",
                choice.provider, choice.id
            ));
        }
    }
    (kept, warnings)
}

/// 读 `settings.json`：文件缺失或**解析失败都不致命**（F63/D）。
///
/// ref `core/settings-manager.ts:591-593` 的 `recordError` 把读取/解析失败记成一条
/// `SettingsError`，由 `core/settings-diagnostics.ts:4-9` 转成
/// `type: "warning"`、`Invalid settings file <path>: <msg>`，**启动继续**（用默认值）。
///
/// 此前这里返回 `Err(ExitCode::from(1))`：`settings.json` 打错一个逗号，
/// 程序就再也起不来——与 ref 相反（实测同一份坏文件 TS `rc=0`、pi-rs 曾 `rc=1`）。
/// 建工具集，并把**内置清单**下发给扩展（`pi.getAllTools()` 的数据源）。
///
/// 三个入口（print / rpc / TUI）都要走这里：ref 的 `getAllTools()` 返回全部工具定义，
/// pi-rs 的 runner 只有扩展自己注册的那张表 ⇒ `pi-secrets` 统计内置 `bash` 恒为 0。
fn collected_tools(
    parsed: &pi_cli::args::Args,
) -> Vec<std::sync::Arc<dyn pi_core::tools::tool::Tool>> {
    let tools = pi_cli::print_mode::default_tools(parsed);
    let all = pi_cli::print_mode::all_builtin_tools(parsed);
    pi_cli::ext_tools::set_ctx_builtin_tools(&all, &tools);
    tools
}

/// 把一条 warning 放进 TUI 诊断队列（由 `tui::run` 在会话区呈现）。
///
/// 与 `eprintln!` 的区别：TUI 是 inline 渲染，stderr 的每一行都会把首屏挤下去，
/// 所以运行期诊断一律入队、由渲染层决定位置（ref 的 `showWarning` 同语义）。
fn push_tui_warning(message: String) {
    if let Ok(mut guard) = pi_cli::settings::pending_diagnostics().lock() {
        guard.push(message);
    }
}

/// 是否 TUI 模式（决定 settings 诊断写到哪里）。由 `main` 在分派前显式设置。
static TUI_MODE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

/// `models.json` 的加载/解析错误：**同时**入诊断队列与 stderr。
///
/// 只 `eprintln!` 时 TUI 下根本看不到（首屏被重绘覆盖、stderr 不上面板），
/// 用户只看到"没有可用模型"，不知道是**文件坏了**——真实场景：手改
/// `models.json` 少个括号，表现为"模型全没了"，而错误信息一个字都没露。
/// 队列由 TUI 的启动诊断渲染，非 TUI 路径（rpc/-p）另有一份 stderr。
fn warn_models(error: &str) {
    if let Ok(mut list) = pi_cli::settings::startup_config_diagnostics().lock() {
        list.push(error.to_string());
    }
    eprintln!("Warning: {error}");
}

fn tui_mode() -> bool {
    TUI_MODE.get().copied().unwrap_or(false)
}

fn load_settings(paths: &pi_cli::runtime::Paths) -> Result<pi_cli::settings::Settings, ExitCode> {
    /// 每条警告只打印一次（进程级）。
    ///
    /// 为什么需要：`load_settings` 会被多个装配路径各读一次（TUI 启动时读 theme、
    /// 读 defaultModel，`build_tui_agent_parts` 再读一次算模型），每次都打同一条
    /// 警告 ⇒ 屏幕上重复出现（实测同一份 `defaultThinkingLevel:"turbo"` 出现 3 次）。
    /// 用户看到 3 条一模一样的警告只会以为是 3 个不同问题。
    fn warn_once(message: &str) {
        use std::sync::Mutex;
        static SEEN: std::sync::OnceLock<Mutex<std::collections::HashSet<String>>> =
            std::sync::OnceLock::new();
        let seen = SEEN.get_or_init(|| Mutex::new(std::collections::HashSet::new()));
        let first = seen
            .lock()
            .map(|mut set| set.insert(message.to_string()))
            .unwrap_or(true);
        if !first {
            return;
        }
        // **TUI 模式不能写 stderr**：inline 模式下 stderr 直接画在首行，
        // 会把启动屏挤下一行（实测 TUI 首行就是这条警告）。
        // 改为进转录区上方的启动告警通道（与 `[Extension issues]` 同一条），
        // 由 `TuiState::startup_warnings` 渲染（ref `startupDiagnostics` 亦走
        // `showWarning`，即在会话区内呈现）。
        if tui_mode() {
            pi_cli::settings::pending_diagnostics()
                .lock()
                .map(|mut list| list.push(message.to_string()))
                .ok();
        } else {
            eprintln!("Warning: {message}");
        }
    }
    let path = paths.agent_dir.join("settings.json");
    match std::fs::read_to_string(&path) {
        Ok(text) => match pi_cli::settings::parse(&text) {
            Ok(settings) => {
                pi_cli::settings::apply_http_proxy_settings(&settings);
                // F63/D：语义检查（枚举类）。只警告、不阻断、不改文件。
                for warning in pi_cli::settings::collect_warnings(&settings) {
                    let _ = warning.key;
                    warn_once(&warning.message);
                }
                Ok(settings)
            }
            Err(error) => {
                // ref 文案：`Invalid settings file <path>: <message>`（diagnostics.ts:7）。
                warn_once(&format!(
                    "Invalid settings file {}: {error}",
                    path.display()
                ));
                Ok(pi_cli::settings::Settings::default())
            }
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Ok(pi_cli::settings::Settings::default())
        }
        Err(error) => {
            warn_once(&format!(
                "Invalid settings file {}: {error}",
                path.display()
            ));
            Ok(pi_cli::settings::Settings::default())
        }
    }
}

/// 未识别或未实现的参数一律拒绝；返回 `Some(退出码)` 表示已拒绝。
fn reject_unsupported(parsed: &Args) -> Option<ExitCode> {
    // 未知 flag 不再在这里拒绝：它们可能由扩展 `registerFlag` 认领，
    // 由 `ext_tools::resolve_flags` 在扩展加载后校验（ref `agent-session-services.ts:92-125`）。
    let mut rejected: Vec<String> = Vec::new();
    rejected.extend(parsed.unsupported.iter().cloned());
    if rejected.is_empty() {
        return None;
    }
    eprintln!(
        "pi-rs: 不支持的参数：{}（参数不会被静默忽略；扩展 flag 请由扩展 registerFlag 声明）",
        rejected.join(", ")
    );
    Some(ExitCode::from(1))
}

fn print_help() {
    println!("pi-rs {}\n", pi_core::VERSION);
    println!("AI coding assistant with read, bash, edit, write tools\n");
    println!("Usage:\n  pi-rs [options] [--] [@files...] [messages...]\n");
    println!("Options:");
    println!(r#"  --provider <name>              Provider name (default: google)"#);
    println!(
        r#"  --model <pattern>              Model pattern or ID (supports "provider/id" and optional ":<thinking>")"#
    );
    println!(r#"  --api-key <key>                API key (defaults to env vars)"#);
    println!(
        r#"  --system-prompt <text>         System prompt (default: coding assistant prompt)"#
    );
    println!(
        r#"  --append-system-prompt <text>  Append text or file contents to the system prompt (can be used multiple times)"#
    );
    println!(r#"  --mode <mode>                  Output mode: text (default), json, or rpc"#);
    println!(r#"  --print, -p                    Non-interactive mode: process prompt and exit"#);
    println!(r#"  --continue, -c                 Continue previous session"#);
    println!(r#"  --resume, -r                   Select a session to resume"#);
    println!(r#"  --session <path|id>            Use specific session file or partial UUID"#);
    println!(
        r#"  --session-id <id>              Use exact project session ID, creating it if missing"#
    );
    println!(r#"  --session-dir <dir>            Directory for session storage and lookup"#);
    println!(r#"  --no-session                   Don't save session (ephemeral)"#);
    println!(r#"  --name, -n <name>              Set session display name"#);
    println!(
        r#"  --models <patterns>            Comma-separated model patterns for Ctrl+P cycling"#
    );
    println!(
        r#"  --no-tools, -nt                Disable all tools by default (built-in and extension)"#
    );
    println!(
        r#"  --no-builtin-tools, -nbt       Disable built-in tools by default but keep extension/custom tools enabled"#
    );
    println!(
        r#"  --tools, -t <tools>            Comma-separated allowlist of tool names to enable"#
    );
    println!(
        r#"  --exclude-tools, -xt <tools>   Comma-separated denylist of tool names to disable"#
    );
    println!(
        r#"  --thinking <level>             Set thinking level: off, minimal, low, medium, high, xhigh, max"#
    );
    println!(
        r#"  --no-context-files, -nc        Disable AGENTS.md and CLAUDE.md discovery and loading"#
    );
    println!(
        r#"  --list-models [search]         List available models (with optional fuzzy search)"#
    );
    println!(
        r#"  --extension, -e <path>         Load an extension file (can be used multiple times)
  --list-tools                   List available tools (built-in and extension)"#
    );
    println!(
        r#"  --verbose                      Force verbose startup (accepted; this build always shows the full startup banner)"#
    );
    println!(r#"  --tui-mode <mode>              TUI mode: regular (default) or fullscreen"#);
    println!(
        r#"  --offline                      Disable startup network operations (same as PI_OFFLINE=1)"#
    );
    println!(r#"  --help, -h                     Show this help"#);
    println!(r#"  --version, -v                  Show version number"#);
    println!("\nBuilt-in tools:");
    println!("  read                      Read a file");
    println!("  bash                      Run a bash command");
    println!("  edit                      Exact string replacement");
    println!("  write                     Create or overwrite a file");
    println!("  grep / find / ls          Read-only search (opt-in)");
    println!("  powershell                Run PowerShell (Windows only)");
    println!("\nExtensions (node required):");
    println!("  <agentDir>/extensions/*/index.mjs|index.js   loaded as-is (native ESM)");
    println!("  <agentDir>/extensions/*/index.ts|index.mts   requires jiti; set PI_JITI to its package dir");
    println!("  PI_NODE=<path>                               use a specific node binary");
    println!("  PI_JITI=<dir>                                jiti package dir for .ts extensions");
    println!("  --list-tools                                 show built-in and extension tools");
    println!("  Missing node or jiti never blocks other features: extensions are skipped with a warning.");
    // 未实现的只有**子命令**（选项全部可用，`Args::unsupported` 为空）。
    // 这条清单此前把已实现的 `--fork`/`-e`/`-ne`/`--skill`/`--theme` 等也列成
    // "Not implemented"，与 `--help` 上半部分自相矛盾。
    println!("\nNot implemented in pi-rs (see LIMITATIONS.md):");
    println!("  install / remove / uninstall / update / list / config / auth");
    println!("  (rejected as the first argument: `pi-rs: 不支持的子命令：<name>` and exit 1)");
    println!();
}

#[cfg(test)]
mod enabled_models_tests {
    use super::filter_available_models;
    use pi_cli::tui::ModelChoice;
    use std::collections::BTreeSet;

    fn choice(provider: &str, id: &str) -> ModelChoice {
        ModelChoice {
            provider: provider.to_string(),
            id: id.to_string(),
            name: id.to_string(),
        }
    }

    fn known(items: &[(&str, &str)]) -> BTreeSet<(String, String)> {
        items
            .iter()
            .map(|(provider, id)| ((*provider).to_string(), (*id).to_string()))
            .collect()
    }

    /// 有效项保持顺序；无效项被丢弃并给出与 ref 同文案的告警。
    #[test]
    fn drops_unmatched_and_warns_with_ref_text() {
        let enabled = vec![
            choice("openrouter", "openrouter/free"),
            choice("command-code", "inclusionai/ling-3.1-flash:free"),
            choice("opencode-go", "deepseek-v4.1-flash"),
        ];
        let known = known(&[
            ("openrouter", "openrouter/free"),
            ("command-code", "deepseek/deepseek-v4.1-flash"),
            ("opencode-go", "deepseek-v4.1-flash"),
        ]);
        let (kept, warnings) = filter_available_models(&enabled, &known);
        assert_eq!(
            kept,
            vec![
                choice("openrouter", "openrouter/free"),
                choice("opencode-go", "deepseek-v4.1-flash"),
            ]
        );
        assert_eq!(
            warnings,
            vec![
                "No models match pattern \"command-code/inclusionai/ling-3.1-flash:free\""
                    .to_string()
            ]
        );
    }

    /// 模型 id 自身含 `/`（`provider/id/with/slashes`）时按完整 id 比对，不能二次切分。
    #[test]
    fn keeps_ids_containing_slashes() {
        let enabled = vec![choice("command-code", "deepseek/deepseek-v4.1-flash")];
        let known = known(&[("command-code", "deepseek/deepseek-v4.1-flash")]);
        let (kept, warnings) = filter_available_models(&enabled, &known);
        assert_eq!(kept, enabled);
        assert!(warnings.is_empty());
    }

    /// 同名 id 在不同 provider 下不能互相匹配（`(provider, id)` 是二元组）。
    #[test]
    fn provider_is_part_of_the_key() {
        let enabled = vec![choice("opencode-go", "deepseek-v4.1-flash")];
        let known = known(&[("command-code", "deepseek-v4.1-flash")]);
        let (kept, warnings) = filter_available_models(&enabled, &known);
        assert!(kept.is_empty());
        assert_eq!(
            warnings,
            vec!["No models match pattern \"opencode-go/deepseek-v4.1-flash\"".to_string()]
        );
    }

    #[test]
    fn empty_input_yields_empty_output() {
        let (kept, warnings) = filter_available_models(&[], &known(&[("a", "b")]));
        assert!(kept.is_empty());
        assert!(warnings.is_empty());
    }
}

#[cfg(test)]
mod catalog_only_tests {
    use super::load_builtin_catalog;
    use pi_ai::config::ModelsConfig;

    /// 只放 `auth.json` 的机器（没有 `models.json`、没有 `models-store.json`）
    /// 也必须拿得到模型目录；否则启动直接报
    /// "models.json 中没有名为 openrouter 的 provider"。
    #[test]
    fn embedded_catalog_available_without_any_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        let catalog = load_builtin_catalog(dir.path()).expect("内嵌目录应可用");
        assert!(
            catalog
                .entries()
                .any(|(provider, _)| provider == "openrouter"),
            "内嵌目录应包含 openrouter"
        );
    }

    /// 空 `models.json` + 目录 ⇒ 仍能解析出模型（目录分支）。
    #[test]
    fn empty_models_config_resolves_from_catalog() {
        let dir = tempfile::tempdir().expect("tempdir");
        let catalog = load_builtin_catalog(dir.path()).expect("内嵌目录应可用");
        let (provider, model) = ("openrouter".to_string(), "moonshotai/kimi-k2.6".to_string());
        let resolved = ModelsConfig::default()
            .resolve_with_catalog(&provider, &model, Some(&catalog))
            .expect("空 models.json 也应能解析目录里的模型");
        println!(
            "resolved {}/{} ctx={} api={} base={}",
            resolved.provider_name,
            resolved.model_id,
            resolved.context_window,
            resolved.api,
            resolved.base_url
        );
        assert_eq!(resolved.provider_name, provider);
        assert_eq!(resolved.model_id, model);
    }
}

#[cfg(test)]
mod resumed_cwd_tests {
    use super::resumed_session_cwd;
    use pi_cli::args::{self, Args};
    use pi_cli::runtime::Paths;

    fn args(extra: &[&str]) -> Args {
        let mut argv = vec!["pi-rs".to_string()];
        argv.extend(extra.iter().map(|v| (*v).to_string()));
        args::parse(&argv)
    }

    fn paths(dir: &std::path::Path) -> Paths {
        Paths {
            agent_dir: dir.join("agent"),
            session_dir: dir.join("sess"),
        }
    }

    fn write_session(dir: &std::path::Path, name: &str, cwd: &str) {
        let line = serde_json::json!({
            "type": "session",
            "version": 3,
            "id": "01a1c000-f52d",
            "timestamp": "2026-01-01T00:00:00.000Z",
            "cwd": cwd,
        });
        std::fs::write(dir.join(name), format!("{line}\n")).expect("写会话");
    }

    /// F52/D（真机 E5）：`--session <path>` 的工作目录取**会话头里的 cwd**
    /// （ref `core/session-manager.ts:1779`）。此前用进程 cwd ⇒ 页脚 cwd 没有 `(<branch>)`。
    #[test]
    fn explicit_session_path_uses_header_cwd() {
        let dir = tempfile::tempdir().expect("tempdir");
        let session_dir = dir.path().join("sess");
        let recorded = dir.path().join("recorded");
        std::fs::create_dir_all(&session_dir).expect("建目录");
        std::fs::create_dir_all(&recorded).expect("建目录");
        let file = session_dir.join("2026-01-01T00-00-00-000Z_f52d.jsonl");
        write_session(
            &session_dir,
            "2026-01-01T00-00-00-000Z_f52d.jsonl",
            recorded.to_str().expect("utf8"),
        );
        let parsed = args(&["--session", file.to_str().expect("utf8")]);
        let process_cwd = dir.path().join("process");
        std::fs::create_dir_all(&process_cwd).expect("建目录");
        assert_eq!(
            resumed_session_cwd(&parsed, &paths(dir.path()), &process_cwd),
            Some(recorded)
        );
    }

    /// `-c` **不**取会话头的 cwd：ref `continueRecent()` 直接 `new SessionManager(cwd, …)`
    /// （`session-manager.ts:1791-1800`），cwd 就是进程 cwd。这里钉住这个区别，
    /// 免得以后为了"页脚好看"把 `-c` 也改成读 header（那会与 ref 背离）。
    #[test]
    fn continue_keeps_process_cwd() {
        let dir = tempfile::tempdir().expect("tempdir");
        let recorded = dir.path().join("recorded");
        std::fs::create_dir_all(&recorded).expect("建目录");
        let process_cwd = dir.path().join("process");
        std::fs::create_dir_all(&process_cwd).expect("建目录");
        let agent_dir = dir.path().join("agent");
        std::fs::create_dir_all(&agent_dir).expect("建目录");
        let session_dir = pi_core::session_path::default_session_dir(
            recorded.to_str().expect("utf8"),
            agent_dir.to_str().expect("utf8"),
        );
        std::fs::create_dir_all(&session_dir).expect("建目录");
        write_session(
            &session_dir,
            "2026-01-01T00-00-00-000Z_f52d.jsonl",
            recorded.to_str().expect("utf8"),
        );
        let parsed = args(&["-c"]);
        let paths = Paths {
            agent_dir,
            session_dir,
        };
        assert_eq!(resumed_session_cwd(&parsed, &paths, &process_cwd), None);
    }

    /// 会话头里的 cwd 已不存在 ⇒ 回落到进程 cwd（不能把工具 cwd 指向不存在的路径）。
    #[test]
    fn missing_recorded_cwd_falls_back() {
        let dir = tempfile::tempdir().expect("tempdir");
        let session_dir = dir.path().join("sess");
        std::fs::create_dir_all(&session_dir).expect("建目录");
        let file = session_dir.join("2026-01-01T00-00-00-000Z_f52d.jsonl");
        write_session(
            &session_dir,
            "2026-01-01T00-00-00-000Z_f52d.jsonl",
            "/nonexistent/f52d-dir",
        );
        let parsed = args(&["--session", file.to_str().expect("utf8")]);
        let process_cwd = dir.path().join("process");
        std::fs::create_dir_all(&process_cwd).expect("建目录");
        assert_eq!(
            resumed_session_cwd(&parsed, &paths(dir.path()), &process_cwd),
            None
        );
    }
}
