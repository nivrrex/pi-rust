//! F248：会话首次落盘必须原子替换；任何写入失败后写入器进入不可保存状态。

use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use pi_ai::message::Message;
use pi_cli::session_writer::SessionWriter;

fn user(text: &str) -> Message {
    Message::User {
        content: pi_ai::UserContent::Text(text.to_string()),
        timestamp: 0,
        extra: serde_json::Map::new(),
    }
}

fn assistant(text: &str) -> Message {
    Message::Assistant(Box::new(pi_ai::types::AssistantMessage {
        role: "assistant".to_string(),
        content: vec![pi_ai::Content::Text {
            text: text.to_string(),
            text_signature: None,
        }],
        api: "openai-completions".to_string(),
        provider: "mock".to_string(),
        model: "mock-model".to_string(),
        response_model: None,
        usage: pi_ai::Usage::default(),
        stop_reason: pi_ai::types::StopReason::Stop,
        error_message: None,
        raw_stop_reason: None,
        end_turn: None,
        response_id: None,
        timestamp: 0,
    }))
}

fn prepare(root: &Path) -> SessionWriter {
    let sessions = root.join("sessions");
    let work = root.join("work");
    std::fs::create_dir_all(&sessions).expect("建会话目录");
    std::fs::create_dir_all(&work).expect("建工作目录");
    SessionWriter::create(&sessions, &work, "mock", "mock-model", "off").expect("建写入器")
}

#[test]
fn first_flush_publishes_the_session_with_an_atomic_rename() {
    let tmp = tempfile::tempdir().expect("临时目录");
    let mut writer = prepare(tmp.path());
    writer
        .append_message(&user("before assistant"))
        .expect("写 user");
    let target = writer.path().to_path_buf();

    let marker = tmp.path().join("staged.marker");
    std::env::set_var("PI_TEST_DELAY_SESSION_PERSIST_MS", "800");
    std::env::set_var("PI_TEST_SESSION_PERSIST_MARKER", &marker);
    let handle = thread::spawn(move || writer.append_message(&assistant("after delay")));
    let started = Instant::now();
    while !marker.exists() {
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "首次落盘应进入已同步但尚未发布的阶段"
        );
        thread::sleep(Duration::from_millis(10));
    }
    assert!(!target.exists(), "临时文件同步完成前不能发布正式会话文件");
    assert!(!handle.is_finished(), "发布前写入线程必须仍在等待");

    let result = handle.join().expect("写入线程不能 panic");
    std::env::remove_var("PI_TEST_DELAY_SESSION_PERSIST_MS");
    std::env::remove_var("PI_TEST_SESSION_PERSIST_MARKER");
    result.expect("首次落盘成功");
    assert!(target.exists(), "原子替换后正式会话文件必须存在");
}

#[test]
fn first_flush_failure_poisons_the_writer() {
    let tmp = tempfile::tempdir().expect("临时目录");
    let mut writer = prepare(tmp.path());
    writer
        .append_message(&user("before assistant"))
        .expect("写 user");
    let target = writer.path().to_path_buf();
    std::fs::create_dir(&target).expect("用目录阻塞正式文件路径");

    let first = writer.append_message(&assistant("must fail")).unwrap_err();
    assert!(
        first.contains("不可保存"),
        "首次失败必须明确不可保存：{first}"
    );
    std::fs::remove_dir(&target).expect("移除阻塞目录");

    let second = writer
        .append_message(&user("must not be accepted"))
        .unwrap_err();
    assert!(
        second.contains("不可保存"),
        "失败后的后续写入必须被拒绝：{second}"
    );
    assert!(!target.exists(), "不可保存状态下不能悄悄创建新文件");
    assert!(
        writer.flush_pending().is_err(),
        "flush_pending 必须拒绝不可保存状态"
    );
    assert!(
        writer.ensure_flushed().is_err(),
        "ensure_flushed 必须拒绝不可保存状态"
    );
}

#[test]
fn append_session_info_failure_poisons_the_target_path() {
    let tmp = tempfile::tempdir().expect("临时目录");
    let mut writer = prepare(tmp.path());
    writer
        .append_message(&assistant("first"))
        .expect("首次落盘");
    let target = writer.path().to_path_buf();
    let original = std::fs::read_to_string(&target).expect("读原会话");
    std::fs::remove_file(&target).expect("移除正式文件");
    std::fs::create_dir(&target).expect("用目录阻塞写入");

    let first = pi_cli::session_writer::append_session_info_to(&target, "renamed").unwrap_err();
    assert!(
        first.contains("不可保存"),
        "session_info 失败必须明确不可保存：{first}"
    );
    std::fs::remove_dir(&target).expect("移除阻塞目录");
    std::fs::write(&target, original).expect("恢复原会话");

    let second = pi_cli::session_writer::append_session_info_to(&target, "renamed").unwrap_err();
    assert!(
        second.contains("不可保存"),
        "同一路径后续写入必须被拒绝：{second}"
    );
}

#[test]
fn append_failure_after_flush_poisons_the_writer() {
    let tmp = tempfile::tempdir().expect("临时目录");
    let mut writer = prepare(tmp.path());
    writer
        .append_message(&assistant("first"))
        .expect("首次落盘");
    let target = writer.path().to_path_buf();
    std::fs::remove_file(&target).expect("移除正式文件");
    std::fs::create_dir(&target).expect("用目录阻塞追加路径");

    let first = writer.append_message(&user("must fail")).unwrap_err();
    assert!(
        first.contains("不可保存"),
        "追加失败必须明确不可保存：{first}"
    );
    std::fs::remove_dir(&target).expect("移除阻塞目录");

    let second = writer
        .append_message(&user("must not be accepted"))
        .unwrap_err();
    assert!(
        second.contains("不可保存"),
        "失败后的后续追加必须被拒绝：{second}"
    );
    assert!(
        writer.ensure_flushed().is_err(),
        "ensure_flushed 必须拒绝不可保存状态"
    );
}
