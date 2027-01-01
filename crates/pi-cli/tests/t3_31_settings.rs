//! P3.5：默认模型解析顺序（`model-resolver.ts:640-712` 的子集）。

use pi_cli::settings::{parse, resolve_model, Settings};

#[test]
fn cli_flags_win_over_settings() {
    let settings = Settings {
        default_tools: None,
        default_project_trust: None,
        shell_path: None,
        default_thinking_level: None,
        theme: None,
        model_thinking_levels: None,
        cache_warming: None,
        external_editor: None,
        pi_ai_summary: None,
        terminal: None,
        images: None,
        enabled_models: None,
        show_hardware_cursor: None,
        default_provider: Some("from-settings".to_string()),
        default_model: Some("settings-model".to_string()),
        compaction: None,
        quiet_startup: None,
        hide_thinking_block: None,
        retry: None,
        steering_mode: None,
        follow_up_mode: None,
        branch_summary: None,
        ..Settings::default()
    };
    let resolved = resolve_model(Some("cli-p"), Some("cli-m"), &settings).expect("可解析");
    assert_eq!(resolved, ("cli-p".to_string(), "cli-m".to_string()));
}

#[test]
fn settings_are_used_when_the_cli_is_silent() {
    let settings = Settings {
        default_tools: None,
        default_project_trust: None,
        shell_path: None,
        default_thinking_level: None,
        theme: None,
        model_thinking_levels: None,
        cache_warming: None,
        external_editor: None,
        pi_ai_summary: None,
        terminal: None,
        images: None,
        enabled_models: None,
        show_hardware_cursor: None,
        default_provider: Some("p".to_string()),
        default_model: Some("m".to_string()),
        compaction: None,
        quiet_startup: None,
        hide_thinking_block: None,
        retry: None,
        steering_mode: None,
        follow_up_mode: None,
        branch_summary: None,
        ..Settings::default()
    };
    assert_eq!(
        resolve_model(None, None, &settings).expect("可解析"),
        ("p".to_string(), "m".to_string())
    );
}

#[test]
fn a_lone_provider_borrows_the_settings_model_and_vice_versa() {
    let settings = Settings {
        default_tools: None,
        default_project_trust: None,
        shell_path: None,
        default_thinking_level: None,
        theme: None,
        model_thinking_levels: None,
        cache_warming: None,
        external_editor: None,
        pi_ai_summary: None,
        terminal: None,
        images: None,
        enabled_models: None,
        show_hardware_cursor: None,
        default_provider: Some("p".to_string()),
        default_model: Some("m".to_string()),
        compaction: None,
        quiet_startup: None,
        hide_thinking_block: None,
        retry: None,
        steering_mode: None,
        follow_up_mode: None,
        branch_summary: None,
        ..Settings::default()
    };
    assert_eq!(
        resolve_model(Some("cli-p"), None, &settings).expect("可解析"),
        ("cli-p".to_string(), "m".to_string())
    );
    assert_eq!(
        resolve_model(None, Some("cli-m"), &settings).expect("可解析"),
        ("p".to_string(), "cli-m".to_string())
    );
}

#[test]
fn half_a_pair_is_an_error_naming_what_is_missing() {
    let empty = Settings::default();
    let error = resolve_model(None, Some("m"), &empty).expect_err("缺 provider 应报错");
    assert!(error.contains("defaultProvider"), "实际：{error}");

    let error = resolve_model(Some("p"), None, &empty).expect_err("缺模型应报错");
    assert!(error.contains("defaultModel"), "实际：{error}");
}

#[test]
fn settings_must_give_both_fields() {
    let only_provider = Settings {
        default_tools: None,
        default_project_trust: None,
        shell_path: None,
        default_thinking_level: None,
        theme: None,
        model_thinking_levels: None,
        cache_warming: None,
        external_editor: None,
        pi_ai_summary: None,
        terminal: None,
        images: None,
        enabled_models: None,
        show_hardware_cursor: None,
        default_provider: Some("p".to_string()),
        default_model: None,
        compaction: None,
        quiet_startup: None,
        hide_thinking_block: None,
        retry: None,
        steering_mode: None,
        follow_up_mode: None,
        branch_summary: None,
        ..Settings::default()
    };
    let error = resolve_model(None, None, &only_provider).expect_err("应报错");
    assert!(error.contains("缺 defaultModel"), "实际：{error}");

    let only_model = Settings {
        default_tools: None,
        default_project_trust: None,
        shell_path: None,
        default_thinking_level: None,
        theme: None,
        model_thinking_levels: None,
        cache_warming: None,
        external_editor: None,
        pi_ai_summary: None,
        terminal: None,
        images: None,
        enabled_models: None,
        show_hardware_cursor: None,
        default_provider: None,
        steering_mode: None,
        follow_up_mode: None,
        branch_summary: None,
        default_model: Some("m".to_string()),
        compaction: None,
        quiet_startup: None,
        hide_thinking_block: None,
        retry: None,
        ..Settings::default()
    };
    let error = resolve_model(None, None, &only_model).expect_err("应报错");
    assert!(error.contains("缺 defaultProvider"), "实际：{error}");
}

#[test]
fn nothing_configured_says_so_instead_of_guessing_a_model() {
    let error = resolve_model(None, None, &Settings::default()).expect_err("应报错");
    assert!(error.contains("没有可用的模型"), "实际：{error}");
    // 原断言要求文案含"未实现"——那是**过时的**：`resolve_initial_model` 之后的
    // 四级回落（`defaultModelPerProvider` 表、`available.first()`）**已实现**
    // （见 F209）。现在要求提示**可操作**：告诉用户怎么配。
    assert!(
        error.contains("--provider") && error.contains("defaultProvider"),
        "应给出可操作的去向（命令行或 settings）：{error}"
    );
    assert!(
        !error.contains("未实现"),
        "回落已实现，文案不该再说未实现：{error}"
    );
}

#[test]
fn parsing_tolerates_absent_fields_and_empty_text() {
    assert_eq!(parse("").expect("空文本可解析"), Settings::default());
    assert_eq!(parse("   ").expect("空白可解析"), Settings::default());
    let parsed = parse(r#"{"defaultProvider":"p","defaultModel":"m"}"#).expect("可解析");
    assert_eq!(parsed.default_provider.as_deref(), Some("p"));
    assert_eq!(parsed.default_model.as_deref(), Some("m"));

    // 设定文件里还有大量本项目未实现的键：**不拒绝**未知字段。
    let with_extras = parse(r#"{"theme":"dark","defaultModel":"m","unknown":{"a":1}}"#)
        .expect("未知键不影响解析");
    assert_eq!(with_extras.default_model.as_deref(), Some("m"));
}

#[test]
fn malformed_settings_report_a_parse_error() {
    assert!(parse("{not json").is_err());
}

/// F296：`images` 段与 `terminal` 的能力覆盖都要能解析出来。
#[test]
fn image_settings_and_terminal_overrides_parse() {
    let settings = parse(
        r#"{
            "images": {"autoResize": false, "blockImages": true},
            "terminal": {"showImages": false, "images": "iterm2", "trueColor": true, "hyperlinks": false}
        }"#,
    )
    .expect("应能解析");
    let images = settings.images.expect("images 段");
    assert_eq!(images.auto_resize, Some(false));
    assert_eq!(images.block_images, Some(true));
    let terminal = settings.terminal.expect("terminal 段");
    assert_eq!(terminal.show_images, Some(false));
    assert_eq!(
        terminal.images_override(),
        Some(Some("iterm2".to_string())),
        "terminal.images 读出协议名"
    );
    assert_eq!(terminal.true_color, Some(true));
    assert_eq!(terminal.hyperlinks, Some(false));

    // `false` ⇒ 强制关闭图片；`auto`/未知值 ⇒ 未覆盖。
    let disabled = parse(r#"{"terminal": {"images": false}}"#).expect("解析");
    assert_eq!(
        disabled
            .terminal
            .and_then(|terminal| terminal.images_override()),
        Some(None)
    );
    let auto = parse(r#"{"terminal": {"images": "auto"}}"#).expect("解析");
    assert_eq!(
        auto.terminal
            .and_then(|terminal| terminal.images_override()),
        None
    );
}
