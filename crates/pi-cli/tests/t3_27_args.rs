//! P3.5：CLI 参数解析的规则（出处见 `pi_cli::args` 各分支的注释）。
//!
//! 重点在两条容易被"静默忽略"的地方：未识别的 `--flag` 必须**被记下来**（由 main 报错），
//! 单横线未知选项必须进错误诊断。

use pi_cli::args::{parse, AppMode, Mode};

fn argv(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| item.to_string()).collect()
}

#[test]
fn positional_arguments_and_at_files_are_separated() {
    let args = parse(&argv(&["hello", "@file.txt", "world"]));
    assert_eq!(args.messages, vec!["hello", "world"]);
    assert_eq!(args.file_args, vec!["file.txt"]);
    assert!(!args.has_errors());
}

#[test]
fn double_dash_stops_parsing_and_keeps_everything_positional() {
    let args = parse(&argv(&["--", "--model", "@x.txt", "rest"]));
    assert_eq!(args.messages, vec!["--model", "rest"]);
    assert_eq!(args.file_args, vec!["x.txt"]);
    assert!(args.model.is_none(), "-- 之后不再解析选项");
}

#[test]
fn unknown_single_dash_option_is_an_error_diagnostic() {
    let args = parse(&argv(&["-x"]));
    assert!(args.has_errors());
    assert_eq!(args.diagnostics[0].message, "Unknown option: -x");
}

#[test]
fn unknown_long_flags_are_recorded_not_ignored() {
    let args = parse(&argv(&[
        "--whatever=1",
        "--other",
        "value",
        "--flag-only",
        "--next",
    ]));
    assert_eq!(
        args.unknown_flags.get("whatever"),
        Some(&Some("1".to_string()))
    );
    assert_eq!(
        args.unknown_flags.get("other"),
        Some(&Some("value".to_string()))
    );
    assert_eq!(args.unknown_flags.get("flag-only"), Some(&None));
    assert_eq!(args.unknown_flags.get("next"), Some(&None));
}

#[test]
fn known_flags_with_values_are_parsed() {
    let args = parse(&argv(&[
        "--provider",
        "mock",
        "--model=claude-x",
        "--api-key",
        "k",
        "--system-prompt",
        "sys",
        "--append-system-prompt",
        "more",
    ]));
    assert_eq!(args.provider.as_deref(), Some("mock"));
    assert_eq!(args.model.as_deref(), Some("claude-x"));
    assert_eq!(args.api_key.as_deref(), Some("k"));
    assert_eq!(args.system_prompt.as_deref(), Some("sys"));
    assert_eq!(args.append_system_prompt, vec!["more"]);
}

#[test]
fn mode_rejects_missing_and_invalid_values_with_the_exact_text() {
    let missing = parse(&argv(&["--mode"]));
    assert!(missing.has_errors());
    assert_eq!(
        missing.diagnostics[0].message,
        "--mode requires text, json, or rpc"
    );

    let invalid = parse(&argv(&["--mode", "xml"]));
    assert!(invalid.has_errors());
    assert_eq!(
        invalid.diagnostics[0].message,
        "Invalid mode \"xml\". Valid values: text, json, rpc"
    );

    let ok = parse(&argv(&["--mode", "rpc"]));
    assert_eq!(ok.mode, Some(Mode::Rpc));
}

#[test]
fn name_requires_a_value() {
    let args = parse(&argv(&["--name"]));
    assert!(args.has_errors());
    assert_eq!(args.diagnostics[0].message, "--name requires a value");
}

#[test]
fn print_eats_a_following_positional_but_not_a_flag() {
    let args = parse(&argv(&["--print", "do it"]));
    assert!(args.print);
    assert_eq!(args.messages, vec!["do it"]);

    let with_flag = parse(&argv(&["--print", "--verbose", "later"]));
    assert!(with_flag.print);
    assert_eq!(
        with_flag.messages,
        vec!["later"],
        "不能把 --verbose 当成位置参数"
    );
}

#[test]
fn list_flags_split_on_commas_and_trim() {
    let args = parse(&argv(&[
        "--tools",
        " read , bash ,, edit ",
        "--exclude-tools=write",
    ]));
    assert_eq!(args.tools, vec!["read", "bash", "edit"]);
    assert_eq!(args.exclude_tools, vec!["write"]);
}

#[test]
fn tool_switches_and_session_flags_set_booleans() {
    let args = parse(&argv(&[
        "--no-tools",
        "--no-session",
        "-c",
        "-r",
        "--offline",
        "--verbose",
    ]));
    assert!(args.no_tools && args.no_session && args.continue_session && args.resume);
    assert!(args.offline && args.verbose);
}

#[test]
fn every_help_flag_is_actually_implemented() {
    let args = parse(&argv(&["--no-extensions", "--theme", "dark", "hi"]));
    // F2/S4：`--no-extensions` 已实现（只跳过发现）。
    assert!(args.no_extensions, "--no-extensions 应已实现");
    // F220：`--theme` 也实现了（追加自定义主题目录）⇒ `unsupported` 已无成员。
    // 这条测试原本叫 `recognized_but_unimplemented_flags_are_listed_…`、
    // 断言 `unsupported == ["--theme"]`；现在改为钉住**不变量**：
    // `--help` 列出的选项全部真正可用，`unsupported` 为空。
    assert!(
        args.unsupported.is_empty(),
        "已无未实现 flag：{:?}",
        args.unsupported
    );
    assert_eq!(args.theme_dirs, vec!["dark".to_string()]);
    assert_eq!(args.messages, vec!["hi"], "--theme 的值不能被当成位置参数");
}

#[test]
fn app_mode_follows_the_spec_priority() {
    let rpc = parse(&argv(&["--mode", "rpc"]));
    assert_eq!(rpc.app_mode(true, true), AppMode::Rpc, "--mode rpc 优先");

    let json_mode = parse(&argv(&["--mode", "json"]));
    assert_eq!(json_mode.app_mode(true, true), AppMode::PrintJson);

    let print = parse(&argv(&["--print"]));
    assert_eq!(print.app_mode(true, true), AppMode::PrintText);

    let no_flags = parse(&argv(&[]));
    assert_eq!(no_flags.app_mode(true, true), AppMode::Interactive);
    assert_eq!(no_flags.app_mode(false, true), AppMode::PrintText);
    assert_eq!(no_flags.app_mode(true, false), AppMode::PrintText);
}

#[test]
fn thinking_validates_levels_at_parse_time() {
    let invalid = parse(&argv(&["--thinking", "bogus"]));
    assert_eq!(
        invalid.thinking, None,
        "非法档位不应写入 parsed.thinking（ref args.ts:157-166）"
    );
    assert!(
        !invalid.has_errors(),
        "非法 thinking 只产生 warning 诊断，不退出 1"
    );
    assert_eq!(invalid.diagnostics.len(), 1);
    assert!(!invalid.diagnostics[0].is_error);
    assert!(invalid.diagnostics[0]
        .message
        .contains("Invalid thinking level \"bogus\""));

    // ref 行为：前一个合法档位不被后续非法值覆盖。
    let keep = parse_args_items(&["--thinking", "high", "--thinking", "bogus"]);
    assert_eq!(keep.thinking.as_deref(), Some("high"));
    assert_eq!(keep.diagnostics.len(), 1);
}

fn parse_args_items(items: &[&str]) -> pi_cli::args::Args {
    let strings: Vec<String> = items.iter().map(|s| (*s).to_string()).collect();
    parse(&strings)
}

#[test]
fn no_context_files_is_accepted_while_other_unimplemented_flags_stay_rejected() {
    for flag in ["--no-context-files", "-nc"] {
        let args = parse(&argv(&[flag]));
        assert!(args.no_context_files, "{flag} 必须置真");
        assert!(
            !args
                .unsupported
                .iter()
                .any(|item| item.contains("no-context-files")),
            "{flag} 不得再进 unsupported：{:?}",
            args.unsupported
        );
        assert!(!args.has_errors(), "{flag} 之后不得有错误诊断");
    }
    // `--tui-mode` 自 P7-1 起放行，`--export`/`--use-theme`/`--theme` 又分别在
    // F215/F216/F220 实现 ⇒ **`--help` 里的选项已无"列了却拒绝"的**。
    // 这里改为验证该不变量：`--help` 列出的每个 flag 都不进 `unsupported`。
    let args = parse(&argv(&["--theme", "x"]));
    assert!(!args.no_context_files);
    assert!(
        args.unsupported.is_empty(),
        "已无未实现 flag，unsupported 应为空：{:?}",
        args.unsupported
    );
    assert!(args.theme_dirs == vec!["x".to_string()], "应收集主题目录");
    let args = parse(&argv(&["--no-context-files=1"]));
    assert!(!args.no_context_files, "带 =值 的形式不得置真");
    assert!(
        args.unknown_flags.contains_key("no-context-files"),
        "带 =值 的形式应落到 unknown_flags：{:?}",
        args.unknown_flags
    );
}
