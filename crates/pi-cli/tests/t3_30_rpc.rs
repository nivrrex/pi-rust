//! P3.5：rpc 的帧格式与五个命令（出处见 `pi_cli::rpc` 各函数注释）。

use pi_cli::rpc::{
    handle_command, handle_line, response_error, response_ok, split_lines, RpcRuntime,
    RpcSessionState,
};
use serde_json::json;

#[derive(Default)]
struct FakeRuntime {
    prompted: Vec<String>,
    steered: Vec<String>,
    followed: Vec<String>,
    aborts: usize,
    levels: Vec<String>,
    models: Vec<String>,
}

impl RpcRuntime for FakeRuntime {
    fn export_html(&mut self, _output_path: &str) -> Result<serde_json::Value, String> {
        Ok(serde_json::json!({ "path": "/tmp/x.html" }))
    }

    fn cycle_model(&mut self) -> Result<Option<serde_json::Value>, String> {
        Ok(Some(serde_json::json!({ "id": "m2", "provider": "p" })))
    }

    fn set_steering_mode(&mut self, _mode: &str) -> Result<(), String> {
        Ok(())
    }

    fn set_follow_up_mode(&mut self, _mode: &str) -> Result<(), String> {
        Ok(())
    }

    fn available_models(&self) -> Result<serde_json::Value, String> {
        Ok(serde_json::json!([{ "id": "m", "provider": "p" }]))
    }

    fn bash(
        &mut self,
        _command: &str,
        _exclude_from_context: bool,
    ) -> Result<serde_json::Value, String> {
        Ok(serde_json::json!({ "output": "", "exitCode": 0 }))
    }

    fn abort_bash(&mut self) -> Result<(), String> {
        Ok(())
    }

    fn available_thinking_levels(&self) -> Result<serde_json::Value, String> {
        Ok(serde_json::json!(["off", "low"]))
    }

    fn cycle_thinking_level(&mut self) -> Result<Option<serde_json::Value>, String> {
        Ok(Some(serde_json::json!({ "level": "low" })))
    }

    fn session_stats(&self) -> Result<serde_json::Value, String> {
        Ok(serde_json::json!({ "totalMessages": 0 }))
    }

    fn set_auto_compaction(&mut self, _enabled: bool) -> Result<(), String> {
        Ok(())
    }

    fn set_auto_retry(&mut self, _enabled: bool) -> Result<(), String> {
        Ok(())
    }

    fn abort_retry(&mut self) -> Result<(), String> {
        Ok(())
    }

    fn set_session_name(&mut self, _name: &str) -> Result<(), String> {
        Ok(())
    }

    fn compact(&mut self, _custom_instructions: Option<&str>) -> Result<serde_json::Value, String> {
        Err("fake runtime: compact is not implemented in this double".to_string())
    }

    fn prompt(&mut self, message: &str) -> Result<(), String> {
        self.prompted.push(message.to_string());
        Ok(())
    }
    fn steer(&mut self, message: &str) -> Result<(), String> {
        self.steered.push(message.to_string());
        Ok(())
    }
    fn follow_up(&mut self, message: &str) -> Result<(), String> {
        self.followed.push(message.to_string());
        Ok(())
    }
    fn abort(&mut self) -> Result<(), String> {
        self.aborts += 1;
        Ok(())
    }
    fn set_thinking_level(&mut self, level: &str) -> Result<(), String> {
        self.levels.push(level.to_string());
        Ok(())
    }
    fn set_model(
        &mut self,
        provider: &str,
        model_id: &str,
    ) -> Result<Option<serde_json::Value>, String> {
        self.models.push(format!("{provider}/{model_id}"));
        Ok(Some(
            serde_json::json!({ "provider": provider, "id": model_id }),
        ))
    }
    fn fork(&self, entry_id: &str, position: &str) -> Result<serde_json::Value, String> {
        let _ = (entry_id, position);
        Ok(serde_json::json!({"cancelled": false}))
    }
    fn clear_queue(&self) -> Result<serde_json::Value, String> {
        Ok(serde_json::json!({}))
    }
    fn switch_session(&self, _session_path: &str) -> Result<serde_json::Value, String> {
        Ok(serde_json::json!({}))
    }
    fn new_session(&self) -> Result<serde_json::Value, String> {
        Ok(serde_json::json!({}))
    }
    fn messages(&self) -> Result<serde_json::Value, String> {
        Ok(serde_json::json!({"messages": []}))
    }
    fn last_assistant_text(&self) -> Result<serde_json::Value, String> {
        Ok(serde_json::json!({}))
    }
    fn entries(&self, _since: Option<&str>) -> Result<serde_json::Value, String> {
        Ok(serde_json::json!({"entries": [], "leafId": null}))
    }
    fn clone_session(&self) -> Result<serde_json::Value, String> {
        Ok(serde_json::json!({"cancelled": false}))
    }
    fn fork_messages(&self) -> Result<serde_json::Value, String> {
        Ok(serde_json::json!({"messages": []}))
    }
    fn tree(&self) -> Result<serde_json::Value, String> {
        Ok(serde_json::json!({"tree": [], "leafId": null}))
    }
    fn state(&self) -> RpcSessionState {
        RpcSessionState {
            model: Some(serde_json::json!({ "provider": "mock", "id": "mock-model" })),
            is_streaming: false,
            steering_mode: "one-at-a-time".to_string(),
            follow_up_mode: "one-at-a-time".to_string(),
            session_file: Some("/tmp/s.jsonl".to_string()),
            session_id: "sid".to_string(),
            message_count: 2,
            pending_message_count: 0,
            thinking_level: "off".to_string(),
            auto_compaction_enabled: true,
            is_compacting: false,
            session_name: None,
        }
    }
}

#[test]
fn the_five_supported_commands_dispatch_to_the_runtime() {
    let mut runtime = FakeRuntime::default();
    for (line, expect_ok) in [
        (json!({"type": "prompt", "message": "hi"}), true),
        (json!({"type": "steer", "message": "s"}), true),
        (json!({"type": "follow_up", "message": "f"}), true),
        (json!({"type": "abort"}), true),
        (json!({"type": "get_state"}), true),
    ] {
        let response = handle_command(&line, &mut runtime);
        assert_eq!(response["success"], expect_ok, "{line}");
        assert_eq!(response["type"], "response");
    }
    assert_eq!(runtime.prompted, vec!["hi"]);
    assert_eq!(runtime.steered, vec!["s"]);
    assert_eq!(runtime.followed, vec!["f"]);
    assert_eq!(runtime.aborts, 1);
}

#[test]
fn async_commands_succeed_without_data() {
    let mut runtime = FakeRuntime::default();
    let response = handle_command(
        &json!({"type": "prompt", "message": "hi", "id": 7}),
        &mut runtime,
    );
    assert_eq!(response["success"], true);
    assert!(response.get("data").is_none(), "异步命令不带 data");
    assert_eq!(response["id"], 7, "id 原样回显");
}

#[test]
fn get_state_returns_the_session_state() {
    let mut runtime = FakeRuntime::default();
    let response = handle_command(&json!({"type": "get_state"}), &mut runtime);
    assert_eq!(response["success"], true);
    assert_eq!(response["data"]["model"]["provider"], "mock");
    assert_eq!(response["data"]["messageCount"], 2);
    assert_eq!(response["data"]["steeringMode"], "one-at-a-time");
    assert_eq!(response["data"]["sessionFile"], "/tmp/s.jsonl");
}

#[test]
fn unimplemented_commands_say_so_instead_of_pretending_to_work() {
    let mut runtime = FakeRuntime::default();
    // 所有 `rpc-types.ts` 命令都已实现；真正未知的命令仍报 `Unknown command`。
    let response = handle_command(&json!({"type": "definitely_not_a_command"}), &mut runtime);
    assert_eq!(response["success"], false);
    assert_eq!(response["command"], "definitely_not_a_command");
    assert_eq!(
        response["error"],
        "Unknown command: definitely_not_a_command"
    );
}

/// P5-4a：`compact` 现在是**已实现**命令（`SUPPORTED` 计数 +1、`RECOGNIZED_UNIMPLEMENTED` -1）。
///
/// 钉住"已分发"这件事：响应来自假运行时的 `compact`（错误文本是假运行时自己的），
/// **不是** `Command not implemented in this version: compact`。反证：未实现的命令仍是后者。
#[test]
fn compact_is_dispatched_instead_of_reported_unimplemented() {
    let mut runtime = FakeRuntime::default();
    let response = handle_command(
        &json!({"type": "compact", "customInstructions": "只保留结论"}),
        &mut runtime,
    );
    assert_eq!(response["command"], "compact");
    assert_eq!(response["success"], false);
    assert_eq!(
        response["error"], "fake runtime: compact is not implemented in this double",
        "响应必须来自已分发的 compact，而不是未实现分支"
    );
    assert_ne!(
        response["error"],
        "Command not implemented in this version: compact"
    );
}

#[test]
fn unknown_commands_use_the_spec_error_text() {
    let mut runtime = FakeRuntime::default();
    let response = handle_command(&json!({"type": "nonsense"}), &mut runtime);
    assert_eq!(response["error"], "Unknown command: nonsense");
    assert_eq!(response["command"], "nonsense");
}

#[test]
fn a_broken_line_reports_a_parse_error_with_the_parse_command_name() {
    let mut runtime = FakeRuntime::default();
    let response = handle_line("{not json", &mut runtime);
    assert_eq!(response["success"], false);
    assert_eq!(response["command"], "parse");
    assert!(response.get("id").is_none(), "解析失败时没有 id");
    assert!(
        response["error"]
            .as_str()
            .unwrap_or_default()
            .starts_with("Failed to parse command: "),
        "实际：{}",
        response["error"]
    );
}

#[test]
fn runtime_errors_become_error_responses_carrying_the_id() {
    struct Failing;
    impl RpcRuntime for Failing {
        fn export_html(&mut self, _output_path: &str) -> Result<serde_json::Value, String> {
            Ok(serde_json::json!({ "path": "/tmp/x.html" }))
        }
        fn cycle_model(&mut self) -> Result<Option<serde_json::Value>, String> {
            Ok(Some(serde_json::json!({ "id": "m2", "provider": "p" })))
        }
        fn set_steering_mode(&mut self, _mode: &str) -> Result<(), String> {
            Ok(())
        }
        fn set_follow_up_mode(&mut self, _mode: &str) -> Result<(), String> {
            Ok(())
        }
        fn available_models(&self) -> Result<serde_json::Value, String> {
            Ok(serde_json::json!([{ "id": "m", "provider": "p" }]))
        }
        fn bash(
            &mut self,
            _command: &str,
            _exclude_from_context: bool,
        ) -> Result<serde_json::Value, String> {
            Ok(serde_json::json!({ "output": "", "exitCode": 0 }))
        }
        fn abort_bash(&mut self) -> Result<(), String> {
            Ok(())
        }
        fn available_thinking_levels(&self) -> Result<serde_json::Value, String> {
            Ok(serde_json::json!(["off", "low"]))
        }
        fn cycle_thinking_level(&mut self) -> Result<Option<serde_json::Value>, String> {
            Ok(Some(serde_json::json!({ "level": "low" })))
        }
        fn session_stats(&self) -> Result<serde_json::Value, String> {
            Ok(serde_json::json!({ "totalMessages": 0 }))
        }
        fn set_auto_compaction(&mut self, _enabled: bool) -> Result<(), String> {
            Ok(())
        }
        fn set_auto_retry(&mut self, _enabled: bool) -> Result<(), String> {
            Ok(())
        }
        fn abort_retry(&mut self) -> Result<(), String> {
            Ok(())
        }
        fn set_session_name(&mut self, _name: &str) -> Result<(), String> {
            Ok(())
        }

        fn compact(
            &mut self,
            _custom_instructions: Option<&str>,
        ) -> Result<serde_json::Value, String> {
            Err("fake runtime: compact is not implemented in this double".to_string())
        }

        fn prompt(&mut self, _message: &str) -> Result<(), String> {
            Err("boom".to_string())
        }
        fn steer(&mut self, _message: &str) -> Result<(), String> {
            Ok(())
        }
        fn follow_up(&mut self, _message: &str) -> Result<(), String> {
            Ok(())
        }
        fn abort(&mut self) -> Result<(), String> {
            Ok(())
        }
        fn set_thinking_level(&mut self, _level: &str) -> Result<(), String> {
            Ok(())
        }
        fn set_model(
            &mut self,
            _provider: &str,
            _model_id: &str,
        ) -> Result<Option<serde_json::Value>, String> {
            Ok(None)
        }
        fn fork(&self, entry_id: &str, _position: &str) -> Result<serde_json::Value, String> {
            let _ = entry_id;
            Ok(serde_json::json!({"cancelled": false}))
        }
        fn clear_queue(&self) -> Result<serde_json::Value, String> {
            Ok(serde_json::json!({}))
        }
        fn switch_session(&self, _session_path: &str) -> Result<serde_json::Value, String> {
            Ok(serde_json::json!({}))
        }
        fn new_session(&self) -> Result<serde_json::Value, String> {
            Ok(serde_json::json!({}))
        }
        fn messages(&self) -> Result<serde_json::Value, String> {
            Ok(serde_json::json!({"messages": []}))
        }
        fn last_assistant_text(&self) -> Result<serde_json::Value, String> {
            Ok(serde_json::json!({}))
        }
        fn entries(&self, _since: Option<&str>) -> Result<serde_json::Value, String> {
            Ok(serde_json::json!({"entries": [], "leafId": null}))
        }
        fn clone_session(&self) -> Result<serde_json::Value, String> {
            Ok(serde_json::json!({"cancelled": false}))
        }
        fn fork_messages(&self) -> Result<serde_json::Value, String> {
            Ok(serde_json::json!({"messages": []}))
        }
        fn tree(&self) -> Result<serde_json::Value, String> {
            Ok(serde_json::json!({"tree": [], "leafId": null}))
        }
        fn state(&self) -> RpcSessionState {
            RpcSessionState {
                thinking_level: "off".to_string(),
                auto_compaction_enabled: true,
                is_compacting: false,
                session_name: None,
                model: None,
                is_streaming: false,
                steering_mode: "one-at-a-time".to_string(),
                follow_up_mode: "one-at-a-time".to_string(),
                session_file: None,
                session_id: "sid".to_string(),
                message_count: 0,
                pending_message_count: 0,
            }
        }
    }
    let response = handle_command(
        &json!({"type": "prompt", "message": "x", "id": "a"}),
        &mut Failing,
    );
    assert_eq!(response["success"], false);
    assert_eq!(response["error"], "boom");
    assert_eq!(response["id"], "a");
}

#[test]
fn frames_split_only_on_lf_and_strip_carriage_returns() {
    // U+2028 在 JSON 字符串里是合法内容，**不能**被当成分隔符。
    let text = "{\"a\":\"x\u{2028}y\"}\r\n{\"b\":1}\n";
    let lines = split_lines(text);
    assert_eq!(lines.len(), 3, "两行 + 末尾空串");
    assert_eq!(lines[0], "{\"a\":\"x\u{2028}y\"}", "\r 被剥掉、U+2028 保留");
    assert_eq!(lines[1], "{\"b\":1}");
}

#[test]
fn response_helpers_produce_the_spec_shapes() {
    let ok = response_ok(Some(&json!(1)), "prompt", None);
    assert_eq!(
        ok,
        json!({"id": 1, "type": "response", "command": "prompt", "success": true})
    );
    let err = response_error(None, "prompt", "bad");
    assert_eq!(
        err,
        json!({"type": "response", "command": "prompt", "success": false, "error": "bad"})
    );
}

#[test]
fn get_tree_is_supported_and_returns_tree_shape() {
    // 对照必须真的触发：`get_tree` 必须在**已实现**列表里（此前它在"已识别但未实现"里）。
    let mut fake = FakeRuntime::default();
    let response = pi_cli::rpc::handle_command(
        &serde_json::json!({"id": "r1", "type": "get_tree"}),
        &mut fake,
    );
    assert_eq!(
        response["success"],
        serde_json::json!(true),
        "{response:#?}"
    );
    assert_eq!(response["command"], "get_tree");
    let data = &response["data"];
    assert!(data.get("tree").is_some(), "响应必须带 tree：{data:#?}");
    assert!(data.get("leafId").is_some(), "响应必须带 leafId：{data:#?}");
}

#[test]
fn get_fork_messages_is_supported_and_returns_messages_shape() {
    let mut fake = FakeRuntime::default();
    let response = pi_cli::rpc::handle_command(
        &serde_json::json!({"id": "r2", "type": "get_fork_messages"}),
        &mut fake,
    );
    assert_eq!(
        response["success"],
        serde_json::json!(true),
        "{response:#?}"
    );
    assert_eq!(response["command"], "get_fork_messages");
    assert!(
        response["data"]["messages"].is_array(),
        "响应必须带 messages 数组：{response:#?}"
    );
}

#[test]
fn fork_is_supported_and_returns_cancelled_shape() {
    // 对照必须真的触发：`fork` 必须在**已实现**列表里（此前它在"已识别但未实现"里，
    // S28 的 B 层第 3 行就是 `Command not implemented in this version: fork`）。
    let mut fake = FakeRuntime::default();
    let response = pi_cli::rpc::handle_command(
        &serde_json::json!({"id": "r3", "type": "fork", "entryId": "m3a"}),
        &mut fake,
    );
    assert_eq!(
        response["success"],
        serde_json::json!(true),
        "{response:#?}"
    );
    assert_eq!(response["command"], "fork");
    assert!(
        response["data"]["cancelled"].is_boolean(),
        "响应必须带 cancelled：{response:#?}"
    );
}

#[test]
fn fork_reports_failure_with_the_ts_error_text() {
    struct Refusing;
    impl RpcRuntime for Refusing {
        fn export_html(&mut self, _output_path: &str) -> Result<serde_json::Value, String> {
            Ok(serde_json::json!({ "path": "/tmp/x.html" }))
        }
        fn cycle_model(&mut self) -> Result<Option<serde_json::Value>, String> {
            Ok(Some(serde_json::json!({ "id": "m2", "provider": "p" })))
        }
        fn set_steering_mode(&mut self, _mode: &str) -> Result<(), String> {
            Ok(())
        }
        fn set_follow_up_mode(&mut self, _mode: &str) -> Result<(), String> {
            Ok(())
        }
        fn available_models(&self) -> Result<serde_json::Value, String> {
            Ok(serde_json::json!([{ "id": "m", "provider": "p" }]))
        }
        fn bash(
            &mut self,
            _command: &str,
            _exclude_from_context: bool,
        ) -> Result<serde_json::Value, String> {
            Ok(serde_json::json!({ "output": "", "exitCode": 0 }))
        }
        fn abort_bash(&mut self) -> Result<(), String> {
            Ok(())
        }
        fn available_thinking_levels(&self) -> Result<serde_json::Value, String> {
            Ok(serde_json::json!(["off", "low"]))
        }
        fn cycle_thinking_level(&mut self) -> Result<Option<serde_json::Value>, String> {
            Ok(Some(serde_json::json!({ "level": "low" })))
        }
        fn session_stats(&self) -> Result<serde_json::Value, String> {
            Ok(serde_json::json!({ "totalMessages": 0 }))
        }
        fn set_auto_compaction(&mut self, _enabled: bool) -> Result<(), String> {
            Ok(())
        }
        fn set_auto_retry(&mut self, _enabled: bool) -> Result<(), String> {
            Ok(())
        }
        fn abort_retry(&mut self) -> Result<(), String> {
            Ok(())
        }
        fn set_session_name(&mut self, _name: &str) -> Result<(), String> {
            Ok(())
        }

        fn compact(
            &mut self,
            _custom_instructions: Option<&str>,
        ) -> Result<serde_json::Value, String> {
            Err("fake runtime: compact is not implemented in this double".to_string())
        }

        fn prompt(&mut self, _m: &str) -> Result<(), String> {
            Ok(())
        }
        fn steer(&mut self, _m: &str) -> Result<(), String> {
            Ok(())
        }
        fn follow_up(&mut self, _m: &str) -> Result<(), String> {
            Ok(())
        }
        fn abort(&mut self) -> Result<(), String> {
            Ok(())
        }
        fn set_thinking_level(&mut self, _l: &str) -> Result<(), String> {
            Ok(())
        }
        fn set_model(&mut self, _p: &str, _m: &str) -> Result<Option<serde_json::Value>, String> {
            Ok(None)
        }
        fn tree(&self) -> Result<serde_json::Value, String> {
            Ok(serde_json::json!({"tree": [], "leafId": null}))
        }
        fn clear_queue(&self) -> Result<serde_json::Value, String> {
            Ok(serde_json::json!({}))
        }
        fn switch_session(&self, _session_path: &str) -> Result<serde_json::Value, String> {
            Ok(serde_json::json!({}))
        }
        fn new_session(&self) -> Result<serde_json::Value, String> {
            Ok(serde_json::json!({}))
        }
        fn messages(&self) -> Result<serde_json::Value, String> {
            Ok(serde_json::json!({"messages": []}))
        }
        fn last_assistant_text(&self) -> Result<serde_json::Value, String> {
            Ok(serde_json::json!({}))
        }
        fn entries(&self, _since: Option<&str>) -> Result<serde_json::Value, String> {
            Ok(serde_json::json!({"entries": [], "leafId": null}))
        }
        fn clone_session(&self) -> Result<serde_json::Value, String> {
            Ok(serde_json::json!({"cancelled": false}))
        }
        fn fork_messages(&self) -> Result<serde_json::Value, String> {
            Ok(serde_json::json!({"messages": []}))
        }
        fn fork(&self, _entry_id: &str, _position: &str) -> Result<serde_json::Value, String> {
            // 与 TS 一致的文案〔`agent-session-runtime.ts:275`〕。
            Err("Invalid entry ID for forking".to_string())
        }
        fn state(&self) -> RpcSessionState {
            RpcSessionState {
                model: None,
                is_streaming: false,
                steering_mode: "one-at-a-time".to_string(),
                follow_up_mode: "one-at-a-time".to_string(),
                session_file: None,
                session_id: String::new(),
                message_count: 0,
                pending_message_count: 0,
                thinking_level: "off".to_string(),
                auto_compaction_enabled: true,
                is_compacting: false,
                session_name: None,
            }
        }
    }
    let response = pi_cli::rpc::handle_command(
        &serde_json::json!({"id": "r4", "type": "fork", "entryId": "nope"}),
        &mut Refusing,
    );
    assert_eq!(response["success"], serde_json::json!(false));
    assert_eq!(
        response["error"],
        serde_json::json!("Invalid entry ID for forking")
    );
}

#[test]
fn clone_is_supported_and_returns_cancelled_shape() {
    // `clone` 此前在"已识别但未实现"里；它复用 `fork` 的 `position: "at"`.
    let mut fake = FakeRuntime::default();
    let response =
        pi_cli::rpc::handle_command(&serde_json::json!({"id": "r5", "type": "clone"}), &mut fake);
    assert_eq!(
        response["success"],
        serde_json::json!(true),
        "{response:#?}"
    );
    assert_eq!(response["command"], "clone");
    assert!(
        response["data"]["cancelled"].is_boolean(),
        "响应必须带 cancelled：{response:#?}"
    );
}

#[test]
fn set_session_name_rejects_an_empty_name_like_the_typescript_rpc() {
    // ref `rpc-mode.ts:661-668`：`name.trim()` 为空 ⇒ `Session name cannot be empty`。
    let mut runtime = FakeRuntime::default();
    let response = handle_line(
        r#"{"id":9,"type":"set_session_name","name":"   "}"#,
        &mut runtime,
    );
    assert_eq!(response["success"], false);
    assert_eq!(response["error"], "Session name cannot be empty");
}

#[test]
fn set_session_name_is_accepted() {
    let mut runtime = FakeRuntime::default();
    let response = handle_line(
        r#"{"id":10,"type":"set_session_name","name":"重命名"}"#,
        &mut runtime,
    );
    assert_eq!(response["success"], true, "{response}");
    assert_eq!(response["command"], "set_session_name");
}

#[test]
fn runtime_toggles_are_accepted() {
    // ref `rpc-mode.ts:540-557`：三个运行期开关都回 `success:true`。
    let mut runtime = FakeRuntime::default();
    for line in [
        r#"{"id":11,"type":"set_auto_compaction","enabled":false}"#,
        r#"{"id":12,"type":"set_auto_retry","enabled":false}"#,
        r#"{"id":13,"type":"abort_retry"}"#,
    ] {
        let response = handle_line(line, &mut runtime);
        assert_eq!(response["success"], true, "{line} => {response}");
    }
}

#[test]
fn get_session_stats_is_dispatched() {
    let mut runtime = FakeRuntime::default();
    let response = handle_line(r#"{"id":14,"type":"get_session_stats"}"#, &mut runtime);
    assert_eq!(response["success"], true, "{response}");
    assert_eq!(response["data"]["totalMessages"], 0);
}

#[test]
fn session_stats_counts_messages_and_usage_like_the_typescript_session() {
    use pi_cli::rpc_session::session_stats_json;
    use pi_core::session::SessionEntry;
    let user = SessionEntry::Message {
        id: "1".into(),
        parent_id: None,
        timestamp: String::new(),
        message: pi_ai::Message::User {
            content: pi_ai::UserContent::Text("hi".into()),
            timestamp: 0,
            extra: serde_json::Map::new(),
        },
        extra: serde_json::Map::new(),
    };
    let assistant = SessionEntry::Message {
        id: "2".into(),
        parent_id: Some("1".into()),
        timestamp: String::new(),
        message: pi_ai::Message::Assistant(Box::new(pi_ai::AssistantMessage {
            role: "assistant".into(),
            response_model: None,
            content: vec![pi_ai::Content::ToolCall {
                id: "call_1".into(),
                name: "read".into(),
                arguments: serde_json::Map::new(),
                thought_signature: None,
            }],
            api: "openai-completions".into(),
            provider: "mock".into(),
            model: "m".into(),
            usage: pi_ai::Usage {
                input: 10,
                output: 5,
                cache_read: 2,
                cache_write: 0,
                cache_write_1h: None,
                reasoning: None,
                total_tokens: 17,
                cost: pi_ai::Cost {
                    input: 0.0,
                    output: 0.0,
                    cache_read: 0.0,
                    cache_write: 0.0,
                    total: 0.25,
                },
            },
            stop_reason: pi_ai::StopReason::ToolUse,
            error_message: None,
            raw_stop_reason: None,
            end_turn: None,
            response_id: None,
            timestamp: 0,
        })),
        extra: serde_json::Map::new(),
    };
    let stats = session_stats_json(None, Some("sess-1"), &[user, assistant]);
    assert_eq!(stats["userMessages"], 1);
    assert_eq!(stats["assistantMessages"], 1);
    assert_eq!(stats["toolCalls"], 1);
    assert_eq!(stats["totalMessages"], 2);
    assert_eq!(stats["tokens"]["input"], 10);
    assert_eq!(stats["tokens"]["cacheRead"], 2);
    assert_eq!(stats["tokens"]["total"], 17);
    assert_eq!(stats["sessionId"], "sess-1");
}

#[test]
fn thinking_level_commands_follow_the_typescript_shapes() {
    // ref `rpc-mode.ts:504-515`：一个返回 `{levels}`，一个返回 `{level}`。
    let mut runtime = FakeRuntime::default();
    let levels = handle_line(
        r#"{"id":15,"type":"get_available_thinking_levels"}"#,
        &mut runtime,
    );
    assert_eq!(levels["success"], true, "{levels}");
    assert_eq!(levels["data"]["levels"][0], "off");

    let cycled = handle_line(r#"{"id":16,"type":"cycle_thinking_level"}"#, &mut runtime);
    assert_eq!(cycled["success"], true, "{cycled}");
    assert_eq!(cycled["data"]["level"], "low");
}

#[test]
fn bash_commands_are_dispatched_with_the_typescript_fields() {
    // ref `rpc-mode.ts:563-589`：`bash` 回 `{output, exitCode, ...}`，`abort_bash` 回 success。
    let mut runtime = FakeRuntime::default();
    let ran = handle_line(
        r#"{"id":17,"type":"bash","command":"echo hi","excludeFromContext":true}"#,
        &mut runtime,
    );
    assert_eq!(ran["success"], true, "{ran}");
    assert_eq!(ran["data"]["exitCode"], 0);

    let aborted = handle_line(r#"{"id":18,"type":"abort_bash"}"#, &mut runtime);
    assert_eq!(aborted["success"], true, "{aborted}");
}

#[test]
fn queue_modes_and_model_listing_are_dispatched() {
    // ref `rpc-mode.ts:486-532`：两个 set_* 回 success，`get_available_models` 回 `{models}`。
    let mut runtime = FakeRuntime::default();
    for line in [
        r#"{"id":19,"type":"set_steering_mode","mode":"all"}"#,
        r#"{"id":20,"type":"set_follow_up_mode","mode":"all"}"#,
    ] {
        let response = handle_line(line, &mut runtime);
        assert_eq!(response["success"], true, "{line} => {response}");
    }
    let models = handle_line(r#"{"id":21,"type":"get_available_models"}"#, &mut runtime);
    assert_eq!(models["success"], true, "{models}");
    assert_eq!(models["data"]["models"][0]["id"], "m");
}

#[test]
fn cycle_model_returns_the_next_model_object() {
    // ref `rpc-mode.ts:482-485`：返回下一个模型对象（无模型时 `null`）。
    let mut runtime = FakeRuntime::default();
    let response = handle_line(r#"{"id":22,"type":"cycle_model"}"#, &mut runtime);
    assert_eq!(response["success"], true, "{response}");
    assert_eq!(response["data"]["id"], "m2");
}

#[test]
fn export_html_is_dispatched() {
    // ref `rpc-mode.ts:600-603`：返回 `{path}`。
    let mut runtime = FakeRuntime::default();
    let response = handle_line(r#"{"id":23,"type":"export_html"}"#, &mut runtime);
    assert_eq!(response["success"], true, "{response}");
    assert_eq!(response["data"]["path"], "/tmp/x.html");
}
