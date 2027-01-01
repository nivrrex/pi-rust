//! `grep` 工具：搜索文件内容（委托外部 `rg`，不自动下载）。
//!
//! 对应上游 `packages/coding-agent/src/core/tools/grep.ts`：
//! - schema：`pattern` / `path` / `glob` / `ignoreCase` / `literal` / `context` / `limit`；
//! - 调用：`rg --no-config --json --line-number --color=never --hidden [--ignore-case] [--fixed-strings]
//!   [--glob G] -- <pattern> <path>`（`:162-166`）；
//! - 输出行：`<相对路径>:<行号>: <该行文本>`（`:266-275`），单行超过 `GREP_MAX_LINE_LENGTH`
//!   会被截断（`:277-280`）；
//! - 无匹配 → `No matches found`（`:255-259`）；
//! - 达到 limit → 追加 `<N> matches limit reached. Use limit=<2N> for more, or refine pattern`
//!   （`:288-293`）；字节超限 → `<size> limit reached`；行被截断 →
//!   `Some lines truncated to <N> chars. Use read tool to see full lines`。
//!
//! 与上游的**唯一区别**：`rg` 缺失时**不尝试下载**，直接返回带安装指引的错误（本批要求）。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use super::read_text::{format_size, truncate_head, DEFAULT_MAX_BYTES};
use super::tool::{Tool, ToolContext, ToolResult};

/// 默认匹配上限（`grep.ts:41`）。
const DEFAULT_LIMIT: usize = 100;
/// 单行最长字符数（上游 `truncate.ts` 的 `GREP_MAX_LINE_LENGTH`）。
const GREP_MAX_LINE_LENGTH: usize = 500;

/// `grep` 工具。
#[derive(Debug, Default)]
pub struct GrepTool;

/// 参数 schema（`grep.ts:29-39`）。
#[must_use]
pub fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "pattern": {"type": "string", "description": "Search pattern (regex or literal string)"},
            "path": {"type": "string", "description": "Directory or file to search (default: current directory)"},
            "glob": {"type": "string", "description": "Filter files by glob pattern, e.g. '*.ts' or '**/*.spec.ts'"},
            "ignoreCase": {"type": "boolean", "description": "Case-insensitive search (default: false)"},
            "literal": {"type": "boolean", "description": "Treat pattern as literal string instead of regex (default: false)"},
            "context": {"type": "number", "description": "Number of lines to show before and after each match (default: 0)"},
            "limit": {"type": "number", "description": "Maximum number of matches to return (default: 100)"}
        },
        "required": ["pattern"]
    })
}

impl Tool for GrepTool {
    fn name(&self) -> &str {
        "grep"
    }

    fn description(&self) -> &str {
        "Search file contents for patterns (respects .gitignore). Returns matches as `path:line: text`."
    }

    fn schema(&self) -> &Value {
        static SCHEMA: std::sync::OnceLock<Value> = std::sync::OnceLock::new();
        SCHEMA.get_or_init(schema)
    }

    fn execute<'a>(
        &'a self,
        arguments: Value,
        context: &'a ToolContext,
        cancel: &'a CancellationToken,
    ) -> futures::future::BoxFuture<'a, ToolResult> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return ToolResult::error("Operation aborted");
            }
            search(&arguments, &context.cwd)
        })
    }
}

/// 构造 `rg` 参数。`--no-config` 保证工具契约不受 `RIPGREP_CONFIG_PATH` 等环境配置影响
/// （upstream #...：grep 工具忽略 ripgrep 配置）。
#[must_use]
fn build_rg_args(pattern: &str, target: &Path, arguments: &Value) -> Vec<String> {
    let mut args: Vec<String> = vec![
        "--no-config".to_string(),
        "--json".to_string(),
        "--line-number".to_string(),
        "--color=never".to_string(),
        "--hidden".to_string(),
    ];
    if arguments.get("ignoreCase").and_then(Value::as_bool) == Some(true) {
        args.push("--ignore-case".to_string());
    }
    if arguments.get("literal").and_then(Value::as_bool) == Some(true) {
        args.push("--fixed-strings".to_string());
    }
    if let Some(glob) = arguments.get("glob").and_then(Value::as_str) {
        args.push("--glob".to_string());
        args.push(glob.to_string());
    }
    args.push("--".to_string());
    args.push(pattern.to_string());
    args.push(target.display().to_string());
    args
}

fn search(arguments: &Value, cwd: &Path) -> ToolResult {
    let Some(pattern) = arguments.get("pattern").and_then(Value::as_str) else {
        return ToolResult::error("pattern is required");
    };
    let requested = arguments
        .get("path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .unwrap_or(".");
    let target: PathBuf = resolve(cwd, requested);
    if !target.exists() {
        return ToolResult::error(format!("Path not found: {}", target.display()));
    }
    let limit = arguments
        .get("limit")
        .and_then(Value::as_f64)
        .filter(|value| value.is_finite() && *value > 0.0)
        .map_or(DEFAULT_LIMIT, |value| value as usize);
    let context_lines = arguments
        .get("context")
        .and_then(Value::as_f64)
        .filter(|value| value.is_finite() && *value > 0.0)
        .map_or(0usize, |value| value as usize);

    let args = build_rg_args(pattern, &target, arguments);

    let output = match Command::new("rg").args(&args).output() {
        Ok(output) => output,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return ToolResult::error(
                "`rg` (ripgrep) is not available. Install it first, e.g. `apt install ripgrep` \
                 (Debian/Ubuntu) or `pacman -S ripgrep` (Arch), then retry.",
            );
        }
        Err(error) => return ToolResult::error(format!("Failed to run ripgrep: {error}")),
    };
    // `rg` 的退出码：0 = 有匹配，1 = 无匹配，2 = 出错（`grep.ts:247-252`）。
    let code = output.status.code().unwrap_or(2);
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    if code != 0 && code != 1 {
        return ToolResult::error(if stderr.is_empty() {
            format!("ripgrep exited with code {code}")
        } else {
            stderr
        });
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut match_lines: Vec<String> = Vec::new();
    let mut match_count = 0usize;
    let mut match_limit_reached = false;
    let mut lines_truncated = false;
    let mut file_lines: HashMap<PathBuf, Option<Vec<String>>> = HashMap::new();
    for line in stdout.lines() {
        if line.trim().is_empty() {
            continue;
        }
        if match_count >= limit {
            break;
        }
        let Ok(event) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if event.get("type").and_then(Value::as_str) != Some("match") {
            continue;
        }
        let data = event.get("data");
        let file_path = data
            .and_then(|data| data.get("path"))
            .and_then(|path| path.get("text"))
            .and_then(Value::as_str);
        let line_number = data
            .and_then(|data| data.get("line_number"))
            .and_then(Value::as_u64);
        let (Some(file_path), Some(line_number)) = (file_path, line_number) else {
            continue;
        };
        let display = display_path(&target, file_path);
        let (text, truncated) = if context_lines == 0 {
            let text = data
                .and_then(|data| data.get("lines"))
                .and_then(|lines| lines.get("text"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .replace("\r\n", "\n")
                .replace('\r', "");
            let text = text.strip_suffix('\n').unwrap_or(&text).to_string();
            truncate_line(&text)
        } else {
            let lines = file_lines
                .entry(PathBuf::from(file_path))
                .or_insert_with(|| {
                    std::fs::read_to_string(file_path)
                        .ok()
                        .map(|text| text.split('\n').map(str::to_string).collect())
                });
            let mut truncated_any = false;
            match lines.as_ref().filter(|lines| !lines.is_empty()) {
                None => {
                    match_lines.push(format!("{display}:{line_number}: (unable to read file)"));
                }
                Some(lines) => {
                    let line_number = usize::try_from(line_number).unwrap_or(usize::MAX);
                    let start_line = line_number.saturating_sub(context_lines).max(1);
                    let end_line = line_number.saturating_add(context_lines).min(lines.len());
                    for current in start_line..=end_line {
                        let source = lines.get(current - 1).map_or("", String::as_str);
                        let sanitized = source.replace('\r', "");
                        let (truncated_text, was_truncated) = truncate_line(&sanitized);
                        truncated_any |= was_truncated;
                        if current == line_number {
                            match_lines.push(format!("{display}:{current}: {truncated_text}"));
                        } else {
                            match_lines.push(format!("{display}-{current}- {truncated_text}"));
                        }
                    }
                }
            }
            (String::new(), truncated_any)
        };
        if context_lines == 0 {
            match_lines.push(format!("{display}:{line_number}: {text}"));
        }
        lines_truncated |= truncated;
        match_count += 1;
        if match_count >= limit {
            match_limit_reached = true;
        }
    }

    if match_count == 0 {
        return ToolResult::text("No matches found");
    }
    let raw = match_lines.join("\n");
    let truncation = truncate_head(&raw, usize::MAX, DEFAULT_MAX_BYTES);
    let mut output = truncation.content.clone();
    let mut notices: Vec<String> = Vec::new();
    let mut details = serde_json::Map::new();
    if match_limit_reached {
        notices.push(format!(
            "{limit} matches limit reached. Use limit={} for more, or refine pattern",
            limit * 2
        ));
        details.insert("matchLimitReached".to_string(), json!(limit));
    }
    if truncation.truncated {
        notices.push(format!("{} limit reached", format_size(DEFAULT_MAX_BYTES)));
        details.insert(
            "truncation".to_string(),
            serde_json::to_value(&truncation).unwrap_or(Value::Null),
        );
    }
    if lines_truncated {
        notices.push(format!(
            "Some lines truncated to {GREP_MAX_LINE_LENGTH} chars. Use read tool to see full lines"
        ));
        details.insert("linesTruncated".to_string(), json!(true));
    }
    if !notices.is_empty() {
        output.push_str("\n\n[");
        output.push_str(&notices.join(". "));
        output.push(']');
    }
    let mut result = ToolResult::text(output);
    if !details.is_empty() {
        result.details = Some(Value::Object(details));
    }
    result
}

/// 把 `rg` 给的路径转成显示形式（ref `grep.ts:137-145` 的 `formatPath`）：
/// 搜索起点是目录时给相对起点的路径（统一 `/`）；搜索起点是单个文件或相对路径含 `..` 时给 basename。
fn display_path(target: &Path, file_path: &str) -> String {
    let path = Path::new(file_path);
    if target.is_dir() {
        if let Ok(relative) = path.strip_prefix(target) {
            if !relative.as_os_str().is_empty()
                && !relative
                    .components()
                    .any(|component| matches!(component, std::path::Component::ParentDir))
            {
                return relative.to_string_lossy().replace('\\', "/");
            }
        }
    }
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| file_path.to_string())
}

/// 单行超长时截断（`grep.ts:277-280`）。
fn truncate_line(line: &str) -> (String, bool) {
    if line.chars().count() <= GREP_MAX_LINE_LENGTH {
        return (line.to_string(), false);
    }
    let truncated: String = line.chars().take(GREP_MAX_LINE_LENGTH).collect();
    (truncated, true)
}

/// `cwd` 相对的路径解析（绝对路径原样返回）。
fn resolve(cwd: &Path, requested: &str) -> PathBuf {
    let path = Path::new(requested);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd.join(path)
    }
}

#[cfg(test)]
mod arg_tests {
    use super::build_rg_args;
    use serde_json::json;
    use std::path::Path;

    #[test]
    fn grep_args_ignore_ambient_ripgrep_config() {
        let args = build_rg_args(
            "needle",
            Path::new("/tmp/work"),
            &json!({"ignoreCase": true, "glob": "*.rs"}),
        );
        assert_eq!(args.first().map(String::as_str), Some("--no-config"));
        assert_eq!(args.last().map(String::as_str), Some("/tmp/work"));
        assert!(args.windows(2).any(|pair| pair == ["--glob", "*.rs"]));
        assert!(args.iter().any(|arg| arg == "--ignore-case"));
        assert!(args.iter().any(|arg| arg == "--json"));
    }
}
