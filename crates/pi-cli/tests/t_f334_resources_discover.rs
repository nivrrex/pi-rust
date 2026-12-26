//! F334：`resources_discover` 事件（ref `agent-session.ts:2940-2965`）。
//!
//! 扩展在加载期返回一个技能目录，pi-rs 要把它并进技能发现结果，
//! 因而**系统提示与 `available_skills` 卡片**里能看到该技能。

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
fn discovered_skills_reach_the_system_prompt() {
    let tmp = tempfile::tempdir().expect("临时目录");
    let agent = tmp.path().join("cfg");
    let sess = tmp.path().join("sess");
    let work = tmp.path().join("work");
    let skills = tmp.path().join("ext-skills/ext-demo");
    let skills2 = tmp.path().join("ext-skills-b/ext-demo2");
    for dir in [&agent, &sess, &work, &skills, &skills2] {
        std::fs::create_dir_all(dir).expect("建目录");
    }
    std::fs::write(
        skills.join("SKILL.md"),
        "---\nname: ext-demo\ndescription: Contributed by an extension\n---\n\nBody.\n",
    )
    .expect("写 SKILL.md");
    std::fs::write(
        skills2.join("SKILL.md"),
        "---\nname: ext-demo2\ndescription: Contributed by a second extension\n---\n\nBody2.\n",
    )
    .expect("写第二份 SKILL.md");
    let ext_dir = agent.join("extensions/demo");
    std::fs::create_dir_all(&ext_dir).expect("建扩展目录");
    std::fs::write(
        ext_dir.join("index.mjs"),
        std::fs::read_to_string(repo_root().join("tools/ext-host/fixtures/resources-ext.mjs"))
            .expect("读夹具"),
    )
    .expect("写扩展");
    std::fs::write(
        ext_dir.join("package.json"),
        r#"{"name":"demo","main":"index.mjs"}"#,
    )
    .expect("写扩展 package.json");
    let ext_dir2 = agent.join("extensions/demo2");
    std::fs::create_dir_all(&ext_dir2).expect("建第二扩展目录");
    std::fs::write(
        ext_dir2.join("index.mjs"),
        r#"export default function (pi) {
  pi.on("resources_discover", () => {
    const dir = process.env.PI_TEST_RESOURCES_DIR2;
    return dir ? { skillPaths: [dir] } : undefined;
  });
}
"#,
    )
    .expect("写第二扩展");

    let request_log = tmp.path().join("requests.jsonl");
    let (_mock, base_url) = start_mock(&request_log);
    std::fs::write(
        agent.join("models.json"),
        serde_json::to_string_pretty(&serde_json::json!({
            "providers": { "openai-completions": {
                "baseUrl": base_url,
                "api": "openai-completions",
                "apiKey": "k",
                "models": [{ "id": "mock-model", "input": ["text"] }],
            }}
        }))
        .expect("序列化"),
    )
    .expect("写 models.json");
    std::fs::write(
        agent.join("settings.json"),
        r#"{"defaultProvider":"openai-completions","defaultModel":"mock-model"}"#,
    )
    .expect("写 settings.json");

    let output = Command::new(env!("CARGO_BIN_EXE_pi-rs"))
        .current_dir(&work)
        .arg("--print")
        .arg("hi")
        .env("PI_CODING_AGENT_DIR", &agent)
        .env("PI_CODING_AGENT_SESSION_DIR", &sess)
        .env("HOME", tmp.path().join("home"))
        .env("PI_TEST_RESOURCES_DIR", tmp.path().join("ext-skills"))
        .env("PI_TEST_RESOURCES_DIR2", tmp.path().join("ext-skills-b"))
        .output()
        .expect("pi-rs 可运行");
    assert!(
        output.status.success(),
        "print 应成功：{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let requests = std::fs::read_to_string(&request_log).expect("读请求日志");
    let first: serde_json::Value =
        serde_json::from_str(requests.lines().next().expect("有请求")).expect("JSON");
    let body = first["body"].as_str().expect("body");
    let body: serde_json::Value = serde_json::from_str(body).expect("请求体 JSON");
    let text = serde_json::to_string(&body).expect("序列化");
    assert!(
        text.contains("ext-demo"),
        "系统提示里应出现扩展贡献的技能：{text}"
    );
    assert!(
        text.contains("ext-demo2"),
        "系统提示里应出现第二个扩展贡献的技能（多个 handler 应累加）：{text}"
    );
}
