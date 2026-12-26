//! F298：`@file` 图片附件（ref `cli/file-processor.ts:23-90` + `initial-message.ts:36-39`
//! + `agent-session.ts:1716-1723`）。
//!
//! 端到端断言：`pi-rs --print "看图" @pic-4x2.jpg` 发出去的请求里，首条 user 消息
//! 是**块数组**，含一个 `type:"image"` 块（jpeg），且图片块排在文本块之后。
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "集成/单元测试允许直接 unwrap/expect/panic：失败即定位，生产代码由 lint-banned 与 workspace lints 约束"
)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

struct MockGuard(Child);
impl Drop for MockGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start_mock(log: &Path) -> (MockGuard, String) {
    use std::io::{BufRead, BufReader};
    let binary = repo_root().join("target/debug/mock-provider");
    assert!(binary.exists(), "先构建 mock-provider");
    let mut child = Command::new(binary)
        .current_dir(repo_root())
        .arg("scenarios/S01.json")
        .arg("--port")
        .arg("0")
        .arg("--request-log")
        .arg(log)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("mock 可启动");
    let port = {
        let stdout = child.stdout.take().expect("stdout");
        let mut lines = BufReader::new(stdout).lines();
        let mut found = None;
        for line in lines.by_ref() {
            let line = line.expect("读 stdout");
            if let Some(rest) = line.strip_prefix("listening ") {
                found = Some(
                    rest.rsplit(':')
                        .next()
                        .expect("端口")
                        .parse::<u16>()
                        .expect("数字"),
                );
                break;
            }
        }
        found.expect("listening")
    };
    (MockGuard(child), format!("http://127.0.0.1:{port}/v1"))
}

#[test]
fn at_file_image_is_sent_as_an_image_block() {
    let tmp = tempfile::tempdir().expect("临时目录");
    let agent = tmp.path().join("cfg");
    let sess = tmp.path().join("sess");
    let work = tmp.path().join("work");
    for dir in [&agent, &sess, &work] {
        std::fs::create_dir_all(dir).expect("建目录");
    }
    let request_log = tmp.path().join("requests.jsonl");
    let (_mock, base_url) = start_mock(&request_log);
    std::fs::write(
        agent.join("models.json"),
        serde_json::to_string_pretty(&serde_json::json!({
            "providers": { "openai-completions": {
                "baseUrl": base_url,
                "api": "openai-completions",
                "apiKey": "k",
                "models": [{ "id": "mock-model", "input": ["text", "image"] }],
            }}
        }))
        .expect("序列化"),
    )
    .expect("写 models.json");
    std::fs::write(
        agent.join("settings.json"),
        serde_json::to_string_pretty(&serde_json::json!({
            "defaultProvider": "openai-completions",
            "defaultModel": "mock-model"
        }))
        .expect("序列化"),
    )
    .expect("写 settings.json");
    // 夹具复制到工作目录，`@pic-4x2.jpg` 用相对路径（ref 会解析成绝对路径）。
    std::fs::copy(
        repo_root().join("fixtures/images/pic-4x2.jpg"),
        work.join("pic-4x2.jpg"),
    )
    .expect("复制夹具");

    let output = Command::new(env!("CARGO_BIN_EXE_pi-rs"))
        .current_dir(&work)
        .arg("--print")
        .arg("看图")
        .arg("@pic-4x2.jpg")
        .env("PI_CODING_AGENT_DIR", &agent)
        .env("PI_CODING_AGENT_SESSION_DIR", &sess)
        .env("HOME", tmp.path().join("home"))
        .output()
        .expect("pi-rs 可运行");
    assert!(
        output.status.success(),
        "print 应成功：{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let requests = std::fs::read_to_string(&request_log).expect("读 requests.jsonl");
    let first: serde_json::Value =
        serde_json::from_str(requests.lines().next().expect("有请求")).expect("请求行是 JSON");
    let body: serde_json::Value =
        serde_json::from_str(first["body"].as_str().expect("body 是字符串")).expect("body 是 JSON");
    let user_message = body["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .find(|message| message["role"] == "user")
        .expect("有 user 消息");
    let blocks = user_message["content"].as_array().expect("块数组");
    assert_eq!(blocks[0]["type"], "text", "文本块在前");
    let text = blocks[0]["text"].as_str().unwrap_or_default();
    assert!(text.contains("看图"), "正文应保留用户消息：{text}");
    assert!(
        text.contains("<file name=") && text.contains("pic-4x2.jpg"),
        "正文应含 `<file>` 引用：{text}"
    );
    // provider 边界是 OpenAI 线上形状：`{"type":"image_url","image_url":{"url":"data:<mime>;base64,…"}}`。
    let image = blocks
        .iter()
        .find_map(|block| block.get("image_url"))
        .expect("应有图片块");
    let url = image["url"].as_str().expect("image_url.url 是字符串");
    assert!(
        url.starts_with("data:image/jpeg;base64,"),
        "图片块应带 jpeg 的 data URL：{}",
        &url[..url.len().min(40)]
    );
    assert!(
        url.len() > "data:image/jpeg;base64,".len() + 32,
        "data URL 应带真实图片数据"
    );
}
