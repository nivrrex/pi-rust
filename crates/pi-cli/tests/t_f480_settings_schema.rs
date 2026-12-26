//! F480：settings.json 全字段解析与上游 0.87.1 `settings-manager.ts` 对齐。
//!
//! 覆盖：完整上游 Settings 字段可解析、嵌套未知字段容忍、`terminal` 的
//! `"auto"` 能力覆盖、legacy migration、timeout/枚举 getter 默认值。

use pi_cli::settings::parse;

#[test]
fn parses_full_upstream_settings_surface() {
    let json = r#"{
        "lastChangelogVersion": "0.87.1",
        "defaultProvider": "open-design",
        "defaultModel": "deepseek-v4.1-flash-1214",
        "defaultThinkingLevel": "high",
        "modelThinkingLevels": {"open-design/deepseek-v4.1-flash-1214": "high"},
        "transport": "auto",
        "steeringMode": "all",
        "followUpMode": "one-at-a-time",
        "theme": "light",
        "compaction": {
            "enabled": true,
            "reserveTokens": 16384,
            "keepRecentTokens": 20000,
            "modelOverrides": {
                "command-code/deepseek/deepseek-v4.1-flash": {"reserveTokens": 150000}
            },
            "unknownCompactionField": 1
        },
        "branchSummary": {"reserveTokens": 16384, "skipPrompt": true, "unknown": true},
        "retry": {
            "enabled": true,
            "maxRetries": 3,
            "baseDelayMs": 2000,
            "maxAgentDelayMs": 60000,
            "provider": {"timeoutMs": 1000, "maxRetries": 2, "maxRetryDelayMs": 30000}
        },
        "hideThinkingBlock": true,
        "showCacheMissNotices": true,
        "externalEditor": "vim",
        "shellPath": "/bin/bash",
        "quietStartup": true,
        "defaultProjectTrust": "always",
        "shellCommandPrefix": "shopt -s expand_aliases",
        "npmCommand": ["mise", "exec", "node@20", "--", "npm"],
        "collapseChangelog": true,
        "enableInstallTelemetry": false,
        "enableAnalytics": false,
        "trackingId": "track-1",
        "packages": ["npm:foo", {"source": "git:bar", "autoload": false}],
        "extensions": ["/tmp/ext-a"],
        "skills": ["/tmp/skills-a"],
        "prompts": ["/tmp/prompts-a"],
        "themes": ["/tmp/themes-a"],
        "enableSkillCommands": false,
        "terminal": {
            "showImages": false,
            "imageWidthCells": 80,
            "clearOnShrink": true,
            "showTerminalProgress": true,
            "hyperlinks": "auto",
            "images": "kitty",
            "trueColor": "auto"
        },
        "images": {"autoResize": false, "blockImages": true},
        "enabledModels": ["open-design/deepseek-v4.1-flash-1214"],
        "defaultTools": ["read", "bash"],
        "doubleEscapeAction": "fork",
        "treeFilterMode": "labeled-only",
        "thinkingBudgets": {"minimal": 100, "low": 200, "medium": 300, "high": 400},
        "editorPaddingX": 2,
        "outputPad": 0,
        "autocompleteMaxVisible": 8,
        "showHardwareCursor": true,
        "markdown": {"codeBlockIndent": "    ", "mermaid": "off"},
        "warnings": {"anthropicExtraUsage": false},
        "sessionDir": "~/sessions-custom",
        "httpProxy": "http://127.0.0.1:7890",
        "httpIdleTimeoutMs": 300000,
        "cacheWarming": "idle",
        "websocketConnectTimeoutMs": "disabled",
        "tuiMode": "fullscreen",
        "fullscreenExitOutput": "resume-hint",
        "fullscreenScrollbar": "hidden",
        "fullscreenCopyOnSelect": false,
        "unknownTopLevel": {"anything": [1, 2, 3]}
    }"#;
    let settings = parse(json).expect("完整合法配置必须可解析");
    assert_eq!(settings.last_changelog_version.as_deref(), Some("0.87.1"));
    assert_eq!(settings.transport_setting(), "auto");
    assert_eq!(settings.steering_mode(), "all");
    assert_eq!(settings.show_cache_miss_notices, Some(true));
    assert_eq!(
        settings.shell_command_prefix.as_deref(),
        Some("shopt -s expand_aliases")
    );
    assert_eq!(settings.npm_command.as_ref().map(Vec::len), Some(5));
    assert_eq!(settings.collapse_changelog, Some(true));
    assert_eq!(settings.enable_install_telemetry, Some(false));
    assert_eq!(settings.tracking_id.as_deref(), Some("track-1"));
    assert_eq!(settings.packages.as_ref().map(Vec::len), Some(2));
    assert_eq!(settings.enable_skill_commands, Some(false));
    assert_eq!(
        settings
            .terminal
            .as_ref()
            .and_then(|t| t.show_terminal_progress),
        Some(true)
    );
    assert_eq!(settings.terminal.as_ref().and_then(|t| t.hyperlinks), None);
    assert_eq!(settings.terminal.as_ref().and_then(|t| t.true_color), None);
    assert_eq!(settings.double_escape_action_setting(), "fork");
    assert_eq!(settings.tree_filter_mode_setting(), "labeled-only");
    assert_eq!(
        settings.thinking_budgets.as_ref().and_then(|b| b.high),
        Some(400)
    );
    assert_eq!(settings.editor_padding_x_setting(), 2);
    assert_eq!(settings.output_pad_setting(), 0);
    assert_eq!(settings.autocomplete_max_visible_setting(), 8);
    assert_eq!(settings.code_block_indent(), "    ");
    assert_eq!(settings.mermaid_rendering_mode(), "off");
    assert_eq!(
        settings
            .warnings
            .as_ref()
            .and_then(|w| w.anthropic_extra_usage),
        Some(false)
    );
    assert_eq!(settings.session_dir.as_deref(), Some("~/sessions-custom"));
    assert_eq!(
        settings.http_proxy.as_deref(),
        Some("http://127.0.0.1:7890")
    );
    assert_eq!(settings.http_idle_timeout_ms().expect("timeout"), 300_000);
    assert_eq!(
        settings.websocket_connect_timeout_ms().expect("timeout"),
        Some(0)
    );
    assert_eq!(settings.cache_warming_mode(), "idle");
    assert_eq!(settings.tui_mode_setting(), "fullscreen");
    assert_eq!(settings.fullscreen_exit_output_setting(), "resume-hint");
    assert_eq!(settings.fullscreen_scrollbar_setting(), "hidden");
    assert!(!settings.fullscreen_copy_on_select_setting());
    let compaction = settings
        .compaction_settings_for(Some(("command-code", "deepseek/deepseek-v4.1-flash")))
        .expect("model override");
    assert_eq!(compaction.reserve_tokens, 150_000);
    assert_eq!(compaction.keep_recent_tokens, 20_000);
}

#[test]
fn migrates_legacy_settings_like_upstream() {
    let settings = parse(
        r#"{
            "queueMode": "all",
            "websockets": true,
            "skills": {"enableSkillCommands": false, "customDirectories": ["/tmp/s"]},
            "retry": {"maxDelayMs": 12345}
        }"#,
    )
    .expect("legacy settings 可解析");
    assert_eq!(settings.steering_mode(), "all");
    assert_eq!(settings.transport_setting(), "websocket");
    assert_eq!(settings.enable_skill_commands, Some(false));
    assert_eq!(
        settings.skills.as_deref(),
        Some(&["/tmp/s".to_string()][..])
    );
    assert_eq!(settings.provider_retry_settings().max_retry_delay_ms, 12345);
}

#[test]
fn timeout_validation_matches_upstream_errors() {
    let bad = parse(r#"{"httpIdleTimeoutMs": "soon"}"#).expect("值类型合法（解析期不校验）");
    assert_eq!(
        bad.http_idle_timeout_ms().unwrap_err(),
        "Invalid httpIdleTimeoutMs setting: soon"
    );
    assert_eq!(
        parse(r#"{"httpIdleTimeoutMs": "disabled"}"#)
            .unwrap()
            .http_idle_timeout_ms()
            .unwrap(),
        0
    );
    assert_eq!(
        parse(r#"{"httpIdleTimeoutMs": 1500.9}"#)
            .unwrap()
            .http_idle_timeout_ms()
            .unwrap(),
        1500
    );
    let bad_ws = parse(r#"{"websocketConnectTimeoutMs": -1}"#).unwrap();
    assert_eq!(
        bad_ws.websocket_connect_timeout_ms().unwrap_err(),
        "Invalid websocketConnectTimeoutMs setting: -1"
    );
}

#[test]
fn user_reported_config_parses_with_model_overrides() {
    let json = r#"{
      "defaultModel": "deepseek-v4.1-flash-1214",
      "defaultProvider": "open-design",
      "defaultThinkingLevel": "high",
      "enabledModels": [
        "xiaomi-token-plan-cn/mimo-v2.6-flash",
        "command-code/deepseek/deepseek-v4.1-flash",
        "opencode-go/deepseek-v4.1-flash",
        "open-design/deepseek-v4.1-flash-1214",
        "openkodo/deepseek-v4.1-flash-1214"
      ],
      "hideThinkingBlock": true,
      "lastChangelogVersion": "0.87.1",
      "packages": [],
      "theme": "light",
      "compaction": {
        "modelOverrides": {
          "command-code/deepseek/deepseek-v4.1-flash": {
            "reserveTokens": 150000
          }
        }
      }
    }"#;
    let settings = parse(json).expect("用户报告配置必须可解析");
    assert_eq!(
        settings
            .compaction_settings_for(Some(("command-code", "deepseek/deepseek-v4.1-flash",)))
            .unwrap()
            .reserve_tokens,
        150_000
    );
    assert_eq!(
        settings
            .compaction_settings_for(Some(("open-design", "deepseek-v4.1-flash-1214")))
            .unwrap()
            .reserve_tokens,
        16_384
    );
}
