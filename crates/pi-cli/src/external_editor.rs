//! 外部编辑器（ref `modes/interactive/external-editor.ts:editInExternalEditor`）。
//!
//! `ctrl+g`（`app.editor.external`）把当前输入写进临时 `prompt.md`，起配置的编辑器，
//! 退出码 0 时把文件内容读回来。此前本项目**完全没有**这条路径：按键什么都不做。

use std::path::Path;
use std::process::Command;

/// 一次外部编辑的结果。
///
/// 与 ref `ExternalEditorResult`（`{status:"complete",content}` / `{status:"failed"}`）
/// 对齐：`Ok(Some(text))` = 完成、`Ok(None)` = 编辑器非零退出（不改输入）、
/// `Err` = 起不来或读写失败。
pub fn edit_in_external_editor(command: &str, content: &str) -> Result<Option<String>, String> {
    let directory = tempdir()?;
    let path = directory.join("prompt.md");
    std::fs::write(&path, content).map_err(|error| format!("write prompt.md: {error}"))?;
    // ref `:…`：`process.stdout.write("Launching external editor: …\nPi will resume when
    // the editor exits.\n")`——用户在编辑器里看到的那两行提示。
    {
        use std::io::Write as _;
        let mut out = std::io::stdout();
        let _ = writeln!(out, "Launching external editor: {command}");
        let _ = writeln!(out, "Pi will resume when the editor exits.");
        let _ = out.flush();
    }
    let mut parts = command.split(' ');
    let program = parts.next().unwrap_or_default();
    if program.is_empty() {
        let _ = std::fs::remove_dir_all(&directory);
        return Err("external editor command is empty".to_string());
    }
    let status = Command::new(program)
        .args(parts)
        .arg(&path)
        // ref 用 `stdio: "inherit"`：编辑器直接占用当前 tty。
        .status();
    let outcome = from_status(status, &path, &directory);
    let _ = std::fs::remove_dir_all(&directory);
    outcome
}

/// 读回编辑结果（ref `:…`：非零退出 ⇒ `failed`；否则 `stripBom` 并去掉**一个**末尾换行）。
fn from_status(
    status: Result<std::process::ExitStatus, std::io::Error>,
    path: &Path,
    _directory: &Path,
) -> Result<Option<String>, String> {
    match status {
        // 起不来（编辑器不存在 / 无权限）：ref 的 `child.on("error")` 解析成 `null` 退出码。
        Err(error) => Err(format!("start external editor: {error}")),
        Ok(status) if !status.success() => Ok(None),
        Ok(_) => {
            let text = std::fs::read_to_string(path)
                .map_err(|error| format!("read prompt.md: {error}"))?;
            Ok(Some(strip_trailing_newline(strip_bom(&text)).to_string()))
        }
    }
}

/// UTF-8 BOM 去掉（ref `stripBom`）。
fn strip_bom(text: &str) -> &str {
    text.strip_prefix('\u{feff}').unwrap_or(text)
}

/// 去掉**一个**末尾换行（ref `content.replace(/\n$/, "")`）。
fn strip_trailing_newline(text: &str) -> &str {
    text.strip_suffix('\n').unwrap_or(text)
}

/// 建临时目录（`std::env::temp_dir` + 唯一名）。
///
/// 不用第三方 crate：目录名由 pid + 纳秒时间戳组成，同一进程内不会重复。
fn tempdir() -> Result<std::path::PathBuf, String> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let path = std::env::temp_dir().join(format!("pi-editor-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&path).map_err(|error| format!("create temp dir: {error}"))?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trailing_newline_and_bom_are_stripped() {
        assert_eq!(strip_bom("\u{feff}hello"), "hello");
        assert_eq!(strip_bom("hello"), "hello");
        assert_eq!(strip_trailing_newline("hello\n"), "hello");
        // **只去掉一个**（ref `replace(/\n$/, "")`）。
        assert_eq!(strip_trailing_newline("hello\n\n"), "hello\n");
        assert_eq!(strip_trailing_newline("hello"), "hello");
    }

    /// 写一个假编辑器脚本（内容写进 `$1`，即 `prompt.md`），返回可直接传给
    /// `external_editor` 的命令串。
    ///
    /// ref 也是 `command.split(" ")` 的**朴素切分**（`external-editor.ts` 的
    /// `options.command.split(" ")`），不做 shell 解析，所以脚本路径不能含空格。
    fn fake_editor(script: &str) -> String {
        let path = std::env::temp_dir().join(format!("pi-fake-editor-{}.sh", std::process::id()));
        std::fs::write(&path, script).expect("写脚本");
        format!("sh {}", path.display())
    }

    /// 编辑器改文件后内容要能读回，且末尾换行按 ref 规则去掉。
    #[test]
    fn editor_output_is_read_back() {
        let command = fake_editor("printf 'edited\\n' > \"$1\"\n");
        let result = edit_in_external_editor(&command, "original").expect("应成功");
        assert_eq!(result.as_deref(), Some("edited"));
    }

    /// 非零退出 ⇒ 不改输入（ref 的 `status: "failed"`）。
    #[test]
    fn non_zero_exit_returns_none() {
        let command = fake_editor("exit 3\n");
        let result = edit_in_external_editor(&command, "original").expect("不是错误");
        assert_eq!(result, None);
    }

    /// 起不来的编辑器 ⇒ `Err`（ref 的 `child.on("error")` 路径）。
    #[test]
    fn missing_editor_is_an_error() {
        let result = edit_in_external_editor("/nonexistent/editor-binary-xyz", "original");
        assert!(result.is_err());
    }
}
