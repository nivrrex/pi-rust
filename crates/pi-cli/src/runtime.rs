//! 运行期路径与 provider 构造（路径部分为纯逻辑，可单测）。
//!
//! 出处：`spec/f-config.md` 第 1 节、`spec/i-cli.md` 第 5 节。

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

/// 配置目录与会话目录。
///
/// - `PI_CODING_AGENT_DIR` 优先，否则 `<home>/.pi/agent`（`CONFIG_DIR_NAME` 缺省 `.pi`）。
///   〔`config.ts:504`、`config.ts:507-509`〕
/// - 会话目录：`--session-dir` 优先于 `PI_CODING_AGENT_SESSION_DIR`；都没有时回落到配置目录
///   下的 `sessions`。**待验证**：TS 侧"都没有"时的具体回落值未从源码确认，这里取配置目录
///   下的 `sessions` 作为工程判断。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    pub agent_dir: PathBuf,
    pub session_dir: PathBuf,
}

/// 把 `~` / `~/x` 展开成 home 下的路径（其他位置出现 `~` 不展开）。
///
/// Windows 分支与 ref `utils/paths.ts:66-98` 的 `normalizePath` 对齐：
/// 先转换 Git Bash/MSYS/Cygwin/WSL 的 `/c/...`、`/mnt/c/...`、`/cygdrive/c/...`
/// 形态，并同时接受 `~\x`。
pub fn expand_tilde(path: &str, home: &str) -> PathBuf {
    expand_tilde_platform(path, home, cfg!(windows))
}

fn expand_tilde_platform(path: &str, home: &str, windows: bool) -> PathBuf {
    let normalized = if windows {
        normalize_windows_shell_path(path)
    } else {
        path.to_string()
    };
    if normalized == "~" {
        return PathBuf::from(home);
    }
    let rest = normalized.strip_prefix("~/").or_else(|| {
        if windows {
            normalized.strip_prefix("~\\")
        } else {
            None
        }
    });
    match rest {
        Some(rest) => PathBuf::from(home).join(rest),
        None => PathBuf::from(normalized),
    }
}

/// 把 Git Bash / MSYS / Cygwin / WSL 的盘符路径转成 Windows 原生路径
/// （ref `utils/paths.ts:66-73` 的 `normalizeWindowsShellPath`）。
#[must_use]
pub fn normalize_windows_shell_path(file_path: &str) -> String {
    if !file_path.starts_with('/') || file_path.starts_with("//") || file_path.contains('\\') {
        return file_path.to_string();
    }
    let mut rest = &file_path[1..];
    let lower = rest.to_ascii_lowercase();
    for prefix in ["mnt/", "cygdrive/"] {
        if lower.starts_with(prefix) {
            rest = &rest[prefix.len()..];
            break;
        }
    }
    let bytes = rest.as_bytes();
    if bytes.is_empty() || !bytes[0].is_ascii_alphabetic() {
        return file_path.to_string();
    }
    if bytes.len() > 1 && bytes[1] != b'/' {
        return file_path.to_string();
    }
    let drive = bytes[0].to_ascii_uppercase() as char;
    let suffix = if bytes.len() > 1 { &rest[2..] } else { "" };
    format!("{drive}:\\{}", suffix.replace('/', "\\"))
}

/// 用户主目录（按平台匹配 Node `os.homedir()`）：
/// - Unix：`HOME` → `USERPROFILE` → `HOMEDRIVE`+`HOMEPATH`；
/// - Windows：`USERPROFILE` → `HOMEDRIVE`+`HOMEPATH`（最后才用归一化后的 `HOME` 兜底）。
///
/// ref `config.ts:528-534` 的 `getAgentDir()` 用 `os.homedir()`；Windows 上 Node
/// `os.homedir()` 读 `USERPROFILE`，**不读 `HOME`**。此前 pi-rust 全平台先读 `HOME`，
/// 当 Windows shell（Git Bash/MSYS/手工环境）把 `HOME` 设成不同盘符或 POSIX 路径时，
/// `.pi/agent/sessions` 会落到错误目录，导致 `-c` 找不到会话。
pub fn home_from(env: &dyn Fn(&str) -> Option<String>) -> String {
    home_from_platform(env, cfg!(windows))
}

fn home_from_platform(env: &dyn Fn(&str) -> Option<String>, windows: bool) -> String {
    fn take(value: Option<String>) -> Option<String> {
        value
            .map(|text| text.trim().to_string())
            .filter(|text| !text.is_empty())
    }
    if windows {
        if let Some(profile) = take(env("USERPROFILE")) {
            return profile;
        }
        if let (Some(drive), Some(path)) = (take(env("HOMEDRIVE")), take(env("HOMEPATH"))) {
            return format!("{drive}{path}");
        }
        return take(env("HOME"))
            .map(|home| normalize_windows_shell_path(&home))
            .unwrap_or_default();
    }
    if let Some(home) = take(env("HOME")) {
        return home;
    }
    if let Some(profile) = take(env("USERPROFILE")) {
        return profile;
    }
    if let (Some(drive), Some(path)) = (take(env("HOMEDRIVE")), take(env("HOMEPATH"))) {
        return format!("{drive}{path}");
    }
    String::new()
}

/// 解析路径。`env` 抽象出来便于单测（生产实现读 `std::env::var`）。
pub fn resolve_paths(
    env: &dyn Fn(&str) -> Option<String>,
    home: &str,
    session_dir_flag: Option<&str>,
    cwd: &std::path::Path,
) -> Paths {
    let agent_dir = match env("PI_CODING_AGENT_DIR") {
        Some(value) if !value.trim().is_empty() => expand_tilde(value.trim(), home),
        Some(_) | None => PathBuf::from(home).join(".pi").join("agent"),
    };
    let session_dir = match session_dir_flag {
        Some(flag) if !flag.trim().is_empty() => expand_tilde(flag.trim(), home),
        Some(_) | None => match env("PI_CODING_AGENT_SESSION_DIR") {
            Some(value) if !value.trim().is_empty() => expand_tilde(value.trim(), home),
            // `settings.sessionDir`（ref `main.ts:676-679`：CLI > 环境变量 > settings > 默认）。
            // 启动期只看全局 settings.json（ref bootstrap 的 projectTrusted=false）。
            Some(_) | None => {
                let configured = std::fs::read_to_string(agent_dir.join("settings.json"))
                    .ok()
                    .and_then(|text| crate::settings::parse(&text).ok())
                    .and_then(|settings| settings.session_dir)
                    .filter(|value| !value.trim().is_empty());
                match configured {
                    Some(value) => expand_tilde(value.trim(), home),
                    None => pi_core::session_path::default_session_dir(
                        &cwd.to_string_lossy(),
                        &agent_dir.to_string_lossy(),
                    ),
                }
            }
        },
    };
    Paths {
        agent_dir,
        session_dir,
    }
}

/// 解析 provider 凭据（stored → `--api-key` → models.json → env；llama.cpp 有本地默认）。
fn provider_credential(
    resolved: &pi_ai::config::ResolvedModel,
    api_key: Option<String>,
) -> Option<pi_ai::credentials::ResolvedCredential> {
    use pi_ai::credentials::{resolve_credential, CredentialSources, ProcessEnv};

    let auth_token_vars = pi_ai::credentials::provider_auth_token_env_vars(&resolved.provider_name);
    let env_vars = pi_ai::credentials::provider_api_key_env_vars(&resolved.provider_name);
    let sources = CredentialSources {
        stored: stored_api_key(&resolved.provider_name),
        cli_api_key: api_key,
        models_json_api_key: resolved.api_key.clone(),
        oauth: None,
        env_auth_token_vars: auth_token_vars,
        env_api_key_vars: env_vars,
    };
    let credential = resolve_credential(&resolved.provider_name, &sources, &ProcessEnv);
    if credential.is_none() && resolved.provider_name == "llama.cpp" {
        Some(pi_ai::credentials::ResolvedCredential {
            source: pi_ai::credentials::AuthSource::ModelsJson,
            value: "local".to_string(),
            detail: "llama.cpp local default".to_string(),
        })
    } else {
        credential
    }
}

/// 该 model 所属 provider 是否已有可用凭据（ref `ModelRuntime.hasConfiguredAuth`）。
///
/// 恢复会话模型前用它判断：无凭据的会话模型不能当成可恢复，即使能解析出模型定义。
#[must_use]
pub fn provider_has_configured_auth(
    resolved: &pi_ai::config::ResolvedModel,
    api_key: Option<String>,
) -> bool {
    provider_credential(resolved, api_key).is_some()
}

/// 按 `models.json` 解析出的模型构造 provider。
///
/// 认证走 `resolve_credential`（stored → `--api-key` → models.json 的 key → env），
/// 顺序由该函数实现，这里只负责把它算出的头交给客户端。
///
/// **provider 名取自 `resolved.provider_name`**（P4-13 步骤 2）。此前这里用
/// `Client::new(base_url, rates)`，而两个 client 的 `new` 把 `provider` 写死成 `"mock"`
/// （`openai.rs:191` / `anthropic.rs:237`）→ opencode-go 的两个特例（发送侧
/// `openai.rs:278`、解码侧 `openai.rs:325`）在生产路径上**永不触发**。现在改走
/// `from_resolved`（构造器早就有，但此前只有测试用）。
pub fn build_provider(
    resolved: &pi_ai::config::ResolvedModel,
    api_key: Option<String>,
) -> Result<std::sync::Arc<dyn pi_ai::Provider>, String> {
    let api = resolved.api.as_str();
    if !matches!(
        api,
        "anthropic-messages" | "openai-completions" | "openai-responses"
    ) {
        return Err(format!("本版本不支持 api\"{api}\""));
    }
    let auth_token_vars = pi_ai::credentials::provider_auth_token_env_vars(&resolved.provider_name);
    let env_vars = pi_ai::credentials::provider_api_key_env_vars(&resolved.provider_name);
    let credential = provider_credential(resolved, api_key);
    // F1-e：**没有任何可用凭据时不要发请求**。ref 在构造 provider 前就要求 resolved key
    // （`provider-composer.ts:304-312`），不会发出不带 Authorization 的请求让服务端回
    // `401 No cookie auth credentials found`。
    if credential.is_none() {
        return Err(format!(
            "Provider \"{}\" 没有可用的 API key：请在 auth.json、--api-key、环境变量（{}）\
             或 models.json 的 apiKey 中提供其一（支持 $VAR / !command 形式）",
            resolved.provider_name,
            auth_token_vars
                .iter()
                .chain(env_vars.iter())
                .cloned()
                .collect::<Vec<_>>()
                .join(" / ")
        ));
    }
    // `authHeader: true` → `Authorization: Bearer <apiKey>`（ref `:237` + `provider-composer.ts:304-307`，
    // 没有 key 时 TS 抛 `authHeader requires a resolved API key`）。
    let mut extra_headers = resolved.headers.clone();
    if resolved.auth_header {
        let key = credential
            .as_ref()
            .map(|found| found.value.clone())
            .ok_or_else(|| {
                format!(
                    "Provider \"{}\": authHeader requires a resolved API key",
                    resolved.provider_name
                )
            })?;
        extra_headers.retain(|(name, _not_value)| !name.eq_ignore_ascii_case("authorization"));
        extra_headers.push(("Authorization".to_string(), format!("Bearer {key}")));
    }

    match api {
        "anthropic-messages" => {
            let client = pi_ai::anthropic::AnthropicMessagesClient::from_resolved(
                resolved,
                pi_ai::anthropic::AuthHeader::default(),
                "",
            );
            let client = match credential {
                // `ANTHROPIC_AUTH_TOKEN` 走 `Authorization: Bearer`（ref
                // `providers/anthropic.ts:24-31`），其余形态默认 `x-api-key`。
                Some(found) if found.source == pi_ai::credentials::AuthSource::EnvAuthToken => {
                    client
                        .with_auth(pi_ai::anthropic::AuthHeader::Bearer)
                        .with_api_key(&found.value)
                }
                Some(found) => client.with_api_key(&found.value),
                None => client,
            };
            Ok(std::sync::Arc::new(client.with_headers(extra_headers)))
        }
        "openai-responses" => {
            // ref `api/openai-responses.ts:113-200`：同一套 `authHeader` 语义
            // （`Authorization: Bearer`），端点是 `{baseUrl}/responses`。
            let client = pi_ai::responses::ResponsesClient::from_resolved(resolved);
            let client = match credential {
                Some(found) => client.with_auth(pi_ai::openai::AuthHeader::Bearer, &found.value),
                None => client,
            };
            Ok(std::sync::Arc::new(client.with_headers(extra_headers)))
        }
        "openai-completions" => {
            let client = pi_ai::openai::ChatCompletionsClient::from_resolved(resolved);
            let client = match credential {
                Some(found) => client.with_auth(pi_ai::openai::AuthHeader::Bearer, &found.value),
                None => client,
            };
            Ok(std::sync::Arc::new(client.with_headers(extra_headers)))
        }
        other => Err(format!("本版本不支持 api\"{other}\"")),
    }
}

/// 从 `<agentDir>/auth.json` 里取某个 provider 的 api key（ref `auth-storage.ts:253-265`）。
///
/// 只处理 `type: "api_key"`；`key` 支持 `$VAR` / `${VAR}` 展开（ref `resolveConfigValue`），
/// `!command` 形态**不支持**（会执行外部命令，按 `.md` 的"不新增外部执行"约定跳过并返回 None）。
#[must_use]
pub fn auth_json_api_key(text: &str, provider: &str) -> Option<String> {
    let parsed: serde_json::Value = serde_json::from_str(text).ok()?;
    let entry = parsed.get(provider)?;
    if entry.get("type").and_then(|value| value.as_str()) != Some("api_key") {
        return None;
    }
    let key = entry.get("key").and_then(|value| value.as_str())?.trim();
    if key.is_empty() || key.starts_with('!') {
        return None;
    }
    Some(expand_config_value(key))
}

/// `$VAR` / `${VAR}` 展开（未定义时原样保留，和 ref 的 `resolveConfigValue` 一致）。
fn expand_config_value(value: &str) -> String {
    if let Some(name) = value
        .strip_prefix("${")
        .and_then(|rest| rest.strip_suffix('}'))
    {
        return std::env::var(name).unwrap_or_else(|_| value.to_string());
    }
    if let Some(name) = value.strip_prefix('$') {
        return std::env::var(name).unwrap_or_else(|_| value.to_string());
    }
    value.to_string()
}

/// 读配置目录下的 `auth.json`（读不到就返回 `None`，不影响其它凭据来源）。
fn stored_api_key(provider: &str) -> Option<String> {
    // 必须用跨平台 `home_from`：Windows 上 `HOME` 通常不存在，用它会算成 `/.pi/agent`，
    // 于是 `auth.json` 永远读不到 ⇒ 真机报"Provider \"openrouter\" 没有可用的 API key"
    // （B-e 只替换了 5 处调用点，**漏了这一处**）。
    let home = home_from(&|key| std::env::var(key).ok());
    let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
    let paths = resolve_paths(&|name| std::env::var(name).ok(), &home, None, &cwd);
    let path = paths.agent_dir.join("auth.json");
    let text = std::fs::read_to_string(&path).ok()?;
    // **文件读到了但解析不了时要说出来**：此前一律 `.ok()?` 静默返回 `None`，
    // 于是"auth.json 写坏了"的表现是 `Provider "x" 没有可用的 API key：请在
    // auth.json、--api-key、环境变量…中提供其一`——用户会去翻环境变量、翻
    // models.json，而真正的原因（凭据文件格式错）一个字都没有。
    // 与 F193 的 `models.json` 同一处理：错误进启动期配置诊断，渲染在帧顶部。
    if serde_json::from_str::<serde_json::Value>(&text).is_err() {
        crate::settings::push_startup_config_diagnostic(&format!(
            "Failed to parse auth.json: not valid JSON\nFile: {}",
            path.display()
        ));
    }
    auth_json_api_key(&text, provider)
}

/// 页脚右侧 `(provider)` 前缀用的**可用 provider 数**。
///
/// ref `interactive-mode.ts:5091-5099` 的 `updateAvailableProviderCount()` 取的是
/// 模型运行时快照里 **可用**（有凭据）模型的 provider 去重数，不是 `models.json` 的
/// provider 条目数：没有凭据的 provider 不进快照。此前 pi-rs 直接用
/// `models_config.providers.len()` ⇒ 多算了没凭据的 provider ⇒ 本应显示 `auto` 时
/// 多出 `(mw-auto)`（T108 golden 是真机同源的 `auto`；实测该环境下未配置凭据的
/// provider 在 TS 侧被丢弃并打 `No models match pattern` 警告）。
#[must_use]
pub fn available_provider_count(
    config: &pi_ai::config::ModelsConfig,
    agent_dir: &std::path::Path,
) -> usize {
    let auth_text = std::fs::read_to_string(agent_dir.join("auth.json")).unwrap_or_default();
    config
        .providers
        .iter()
        .filter(|(name, provider)| {
            // `providers.<id>.apiKey`（ref `core/model-config.ts:232`）或 `auth.json` 里的条目。
            provider
                .get("apiKey")
                .and_then(|value| value.as_str())
                .is_some_and(|key| !key.trim().is_empty())
                || auth_json_api_key(&auth_text, name).is_some()
        })
        .count()
}

/// `/login` 的 provider 候选：`models.json` 里配置过的 ∪ 内置目录里的（去重、按名排序）。
///
/// ref 遍历的是**运行时 registry**（含内置 provider），所以零配置的新机器也能 `/login`。
/// 这两个调用点（启动时写进 `TuiState` 与 `AgentParts`）必须用同一份，
/// 否则会出现"无模型启动能登录、有模型启动 `/login openrouter` 却说没有该 provider"。
#[must_use]
pub fn login_provider_ids(agent_dir: &std::path::Path) -> Vec<String> {
    let mut ids: Vec<String> = std::fs::read_to_string(agent_dir.join("models.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<pi_ai::config::ModelsConfig>(&text).ok())
        .map(|config| config.providers.keys().cloned().collect())
        .unwrap_or_default();
    if let Some(catalog) = load_builtin_catalog(agent_dir) {
        ids.extend(catalog.provider_ids().into_iter().map(str::to_string));
    }
    ids.sort();
    ids.dedup();
    ids
}

/// 加载内置模型目录（P7-6am/M 的实现，P7-7f 从 `main.rs` 挪来以便 TUI 侧也能用）。
///
/// ref 的目录存在 `<agentDir>/models-store.json`（`core/models-store.ts:46-60`，形状为
/// `{provider: {models:[…], checkedAt, etag}}`）；也兼容 oracle 导出的 `{provider:[…]}`。
/// 缺失或解析失败都**不致命**：退回"无目录"。
/// 编译期内置模型目录（来源：`fixtures/models-config/builtin-catalog.json`，由 TS 官方
/// catalog 导出；随二进制分发，保证零配置时 `/login` 有可选 provider 与模型）。
pub const EMBEDDED_CATALOG: &str =
    include_str!("../../../fixtures/models-config/builtin-catalog.json");

pub fn load_builtin_catalog(
    agent_dir: &std::path::Path,
) -> Option<Arc<pi_ai::config::BuiltInCatalog>> {
    // 编译期内置目录：零配置机器（没有 models-store.json）也要能 `/login` 并跑起来，
    // 与 ref 的"运行时 provider registry 含内置 provider"对齐。
    //
    // 目录 JSON 有数百 KB，每次启动都解析会拖慢 `--version` 之外的短命令
    // （`--list-models` / `print` / TUI 启动）；解析结果按进程缓存，只对每个 agent_dir
    // 的 overlay 文件做增量覆盖。
    static EMBEDDED: OnceLock<Option<Arc<pi_ai::config::BuiltInCatalog>>> = OnceLock::new();
    let base = EMBEDDED.get_or_init(|| {
        pi_ai::config::BuiltInCatalog::from_json(EMBEDDED_CATALOG)
            .ok()
            .map(Arc::new)
    });
    // `models-store.json` 是**动态刷新后的缓存**（ref `core/models-store.ts`），按模型 id
    // 覆盖编译期内置目录（`remote-catalog-provider.ts:12-21` 的 `mergeModels`）。
    // 我们从不写这个文件（不联网刷新），但读到就用，保证与 TS 版共用一个配置目录时行为一致。
    let mut overlays = Vec::new();
    for name in ["models-store.json", "pi-official-catalog.json"] {
        let path = agent_dir.join(name);
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        if let Ok(overlay) = pi_ai::config::BuiltInCatalog::from_json(&text) {
            overlays.push(overlay);
        }
    }
    if overlays.is_empty() {
        return base.clone();
    }
    let mut catalog = base.as_ref().map(|catalog| (**catalog).clone());
    for overlay in overlays {
        match catalog.as_mut() {
            Some(base) => base.overlay(&overlay),
            None => catalog = Some(overlay),
        }
    }
    catalog.map(Arc::new)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env_from(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> + use<> {
        let owned: Vec<(String, String)> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |key: &str| {
            owned
                .iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value.clone())
        }
    }

    #[test]
    fn defaults_to_dot_pi_agent_under_home() {
        let cwd = PathBuf::from("/home/u/work");
        let paths = resolve_paths(&env_from(&[]), "/home/u", None, &cwd);
        assert_eq!(paths.agent_dir, PathBuf::from("/home/u/.pi/agent"));
        // 默认会话目录按 cwd 分区（ref `session-manager.ts:589-594`）。
        assert_eq!(
            paths.session_dir,
            PathBuf::from("/home/u/.pi/agent/sessions/--home-u-work--")
        );
    }

    /// 不同 cwd 落在不同目录，`-c` 因此只会看到当前项目的会话。
    #[test]
    fn session_dir_is_partitioned_per_cwd() {
        let env = env_from(&[]);
        let a = resolve_paths(&env, "/home/u", None, &PathBuf::from("/home/u/a"));
        let b = resolve_paths(&env, "/home/u", None, &PathBuf::from("/home/u/b"));
        assert_ne!(a.session_dir, b.session_dir);
        assert_eq!(
            a.session_dir,
            PathBuf::from("/home/u/.pi/agent/sessions/--home-u-a--")
        );
    }

    /// 编码规则：去首斜杠，`/`、`\\`、`:` 一律换 `-`，两端各两个横线。
    /// 覆盖空格、中文、Windows 盘符（与 ref `session-manager.ts:592` 逐字一致）。
    #[test]
    fn session_dir_encoding_matches_ref() {
        let env = env_from(&[("PI_CODING_AGENT_DIR", "/a")]);
        for (cwd, want) in [
            ("/work/pi-rust", "--work-pi-rust--"),
            ("/home/u/my project", "--home-u-my project--"),
            ("/home/u/中文目录", "--home-u-中文目录--"),
            ("C:\\Users\\Admin\\Desktop", "--C--Users-Admin-Desktop--"),
            ("\\\\server\\share\\x", "---server-share-x--"),
        ] {
            let paths = resolve_paths(&env, "/home/u", None, &PathBuf::from(cwd));
            assert_eq!(
                paths.session_dir.file_name().and_then(|n| n.to_str()),
                Some(want),
                "cwd={cwd}"
            );
        }
    }

    /// 主目录解析（B-e）：Windows 上 `HOME` 通常不存在，必须回落到 `USERPROFILE`，
    /// 否则配置目录会算成 `/.pi/agent`（真机表现为"没关联到标准目录"）。
    #[test]
    fn home_prefers_home_then_userprofile() {
        assert_eq!(
            super::home_from(&env_from(&[
                ("HOME", "/home/u"),
                ("USERPROFILE", r"C:\\Users\\u")
            ])),
            "/home/u"
        );
        assert_eq!(
            super::home_from(&env_from(&[("USERPROFILE", r"C:\\Users\\u")])),
            r"C:\\Users\\u"
        );
        assert_eq!(
            super::home_from(&env_from(&[
                ("HOMEDRIVE", "C:"),
                ("HOMEPATH", r"\\Users\\u")
            ])),
            r"C:\\Users\\u"
        );
        assert_eq!(super::home_from(&env_from(&[("HOME", "   ")])), "");
    }

    /// Windows 上 Node `os.homedir()` 读 `USERPROFILE`，不读 `HOME`；HOME 与 USERPROFILE
    /// 不同时（Git Bash / 迁移过 profile / 手动设置 HOME）必须按 USERPROFILE 解析 `.pi`。
    #[test]
    fn windows_userprofile_precedes_home() {
        let env = env_from(&[
            ("HOME", r"E:\Users\Admin"),
            ("USERPROFILE", r"C:\Users\Admin"),
        ]);
        assert_eq!(super::home_from_platform(&env, true), r"C:\Users\Admin");
        let home = super::home_from_platform(&env, true);
        let paths = resolve_paths(
            &env,
            &home,
            None,
            &PathBuf::from(r"C:\Users\Admin\Desktop\OA_Script"),
        );
        assert_eq!(
            paths.agent_dir,
            PathBuf::from(r"C:\Users\Admin").join(".pi").join("agent")
        );
    }

    #[test]
    fn windows_shell_paths_and_tilde_follow_ref_normalization() {
        assert_eq!(
            super::normalize_windows_shell_path("/c/Users/Admin"),
            r"C:\Users\Admin"
        );
        assert_eq!(
            super::normalize_windows_shell_path("/mnt/e/Users/Admin"),
            r"E:\Users\Admin"
        );
        assert_eq!(
            super::normalize_windows_shell_path("/cygdrive/C/Users/Admin"),
            r"C:\Users\Admin"
        );
        assert_eq!(
            super::normalize_windows_shell_path(r"C:/Users/Admin"),
            r"C:/Users/Admin"
        );
        assert_eq!(
            super::expand_tilde_platform(r"~\proj", r"C:\Users\Admin", true),
            PathBuf::from(r"C:\Users\Admin").join("proj")
        );
        assert_eq!(
            super::expand_tilde_platform("/c/work", r"C:\Users\Admin", true),
            PathBuf::from(r"C:\work")
        );
    }

    /// Windows 形态的路径拼接：`USERPROFILE` 下拼 `.pi/agent`，且 session 目录在其下。
    #[test]
    fn windows_home_builds_standard_agent_dir() {
        let env = env_from(&[("USERPROFILE", r"C:\\Users\\Admin")]);
        let home = super::home_from(&env);
        let paths = resolve_paths(&env, &home, None, &PathBuf::from("C:\\Users\\Admin\\proj"));
        assert_eq!(
            paths.agent_dir,
            PathBuf::from(r"C:\\Users\\Admin").join(".pi").join("agent")
        );
        assert_eq!(
            paths.session_dir,
            paths
                .agent_dir
                .join("sessions")
                .join("--C--Users-Admin-proj--")
        );
    }

    #[test]
    fn env_var_overrides_the_agent_dir_and_expands_tilde() {
        let paths = resolve_paths(
            &env_from(&[("PI_CODING_AGENT_DIR", "~/cfg")]),
            "/home/u",
            None,
            &PathBuf::from("/w"),
        );
        assert_eq!(paths.agent_dir, PathBuf::from("/home/u/cfg"));
    }

    #[test]
    fn session_dir_flag_beats_the_env_var() {
        let env = env_from(&[
            ("PI_CODING_AGENT_DIR", "/a"),
            ("PI_CODING_AGENT_SESSION_DIR", "/from-env"),
        ]);
        let cwd = PathBuf::from("/w");
        let paths = resolve_paths(&env, "/home/u", Some("/from-flag"), &cwd);
        assert_eq!(paths.session_dir, PathBuf::from("/from-flag"));
        let without_flag = resolve_paths(&env, "/home/u", None, &cwd);
        assert_eq!(without_flag.session_dir, PathBuf::from("/from-env"));
    }

    #[test]
    fn blank_values_are_treated_as_missing() {
        let paths = resolve_paths(
            &env_from(&[
                ("PI_CODING_AGENT_DIR", "   "),
                ("PI_CODING_AGENT_SESSION_DIR", ""),
            ]),
            "/home/u",
            None,
            &PathBuf::from("/w"),
        );
        assert_eq!(paths.agent_dir, PathBuf::from("/home/u/.pi/agent"));
        assert_eq!(
            paths.session_dir,
            PathBuf::from("/home/u/.pi/agent/sessions/--w--")
        );
    }
}

#[cfg(test)]
mod p79_auth_tests {
    use super::auth_json_api_key;

    /// ref `core/auth-storage.ts:253-265`：`{provider: {type:"api_key", key}}`。
    #[test]
    fn reads_api_key_entries() {
        let text = r#"{"openrouter":{"type":"api_key","key":"sk-or-123"}}"#;
        assert_eq!(
            auth_json_api_key(text, "openrouter"),
            Some("sk-or-123".to_string())
        );
    }

    /// `$VAR` / `${VAR}` 展开（ref `resolveConfigValue`）；变量未定义时原样返回。
    #[test]
    fn expands_env_style_keys() {
        let text = r#"{"openrouter":{"type":"api_key","key":"$PI_TEST_AUTH_KEY"}}"#;
        assert_eq!(
            auth_json_api_key(text, "openrouter"),
            Some("$PI_TEST_AUTH_KEY".to_string()),
            "未定义的变量应原样保留"
        );
        let text = r#"{"openrouter":{"type":"api_key","key":"${PI_TEST_AUTH_KEY}"}}"#;
        assert_eq!(
            auth_json_api_key(text, "openrouter"),
            Some("${PI_TEST_AUTH_KEY}".to_string())
        );
    }

    /// 只认 `api_key`；`oauth` / `!command` / 其它 provider / 空 key 都要返回 None。
    #[test]
    fn ignores_other_credential_forms() {
        let oauth = r#"{"openrouter":{"type":"oauth","access":"a","refresh":"r","expires":1}}"#;
        assert_eq!(auth_json_api_key(oauth, "openrouter"), None);
        let command = r#"{"openrouter":{"type":"api_key","key":"!op read key"}}"#;
        assert_eq!(auth_json_api_key(command, "openrouter"), None);
        let empty = r#"{"openrouter":{"type":"api_key","key":"  "}}"#;
        assert_eq!(auth_json_api_key(empty, "openrouter"), None);
        assert_eq!(
            auth_json_api_key(r#"{"other":{"type":"api_key","key":"k"}}"#, "openrouter"),
            None
        );
        assert_eq!(auth_json_api_key("not json", "openrouter"), None);
    }
}

/// 把解析出的模型信息写进图片管线（F300）：
/// - `inputLimits.images.resize` → 缩放档位（ref `image-process.ts:42` / `read.ts:117`）；
/// - `input` 是否含 `image` → 非视觉模型的省略提示（ref `read.ts:59-64`）。
///
/// 每次"当前模型"变化（启动解析、`/model` 切换、恢复会话）都要调用一次，
/// 工具在调用时读（与 ref 在 `ctx.model` 上**调用时**读同一语义）。
pub fn apply_image_limits(resolved: &pi_ai::config::ResolvedModel) {
    let resize = resolved
        .input_limits
        .as_ref()
        .and_then(|limits| limits.images.as_ref())
        .and_then(|images| images.resize.as_ref())
        .map(|resize| pi_core::image_process::ModelResizeOverride {
            max_width: resize.max_width,
            max_height: resize.max_height,
            max_bytes: resize.max_bytes,
            jpeg_quality: resize.jpeg_quality,
        });
    pi_core::image_process::set_model_image_resize(resize);
    pi_core::image_process::set_model_supports_images(Some(
        resolved.input_supported.iter().any(|kind| kind == "image"),
    ));
}
