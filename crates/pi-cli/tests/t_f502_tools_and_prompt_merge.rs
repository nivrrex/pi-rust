//! F502：工具激活集/覆盖/`excludeTools` 过滤与系统提示 snippet/guidelines 对齐 ref。
//!
//! 基准（ref 实际生效路径）：
//! - `core/sdk.ts:258-265`：`initialActiveToolNames = (options.tools ?? (options.noTools ? [] :
//!   defaultTools ?? defaultActive))` 再滤 `excludeTools`；`options.tools` 优先于 `noTools`。
//! - `core/agent-session.ts:3146-3234`：同名扩展 `Map.set` 覆盖内置定义与工具（保留原插入位）；
//!   `allowedToolNames`（`--tools`）存在时只激活允许名；否则 `includeAllExtensionTools` 激活全部扩展工具。
//! - `agent-session.ts:1347-1369,3178-3192`：snippet 折叠成单行，guidelines trim 去重；无 snippet 的
//!   覆盖定义会移除内置 snippet，但 guidelines 仍按定义表独立生效。
//! - `system-prompt.ts:148-152`：`<tools>` 只列有非空 snippet 的 selectedTools，顺序同 selectedTools。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "集成测试允许直接 unwrap/expect/panic：失败即定位，生产代码由 lint-banned 与 workspace lints 约束"
)]

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

struct MockGuard {
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
    addr: std::net::SocketAddr,
    bodies: Arc<Mutex<Vec<Value>>>,
}

impl Drop for MockGuard {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(self.addr);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn handle_conn(mut stream: TcpStream, bodies: &Arc<Mutex<Vec<Value>>>) {
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("超时");
    let mut reader = BufReader::new(stream.try_clone().expect("克隆"));
    let mut len = 0usize;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            return;
        }
        let t = line.trim_end_matches(['\r', '\n']);
        if t.is_empty() {
            break;
        }
        if let Some(v) = t.to_ascii_lowercase().strip_prefix("content-length:") {
            len = v.trim().parse().unwrap_or(0);
        }
    }
    let mut buf = vec![0_u8; len];
    if len > 0 {
        reader.read_exact(&mut buf).expect("读 body");
    }
    if let Ok(v) = serde_json::from_slice::<Value>(&buf) {
        bodies.lock().expect("锁").push(v);
    }
    let payload = concat!(
        "data: {\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"ok\"},\"finish_reason\":null}]}\n\n",
        "data: {\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":1,\"completion_tokens\":1,\"total_tokens\":2}}\n\n",
        "data: [DONE]\n\n"
    );
    let resp = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
        payload.len()
    );
    stream.write_all(resp.as_bytes()).expect("写响应");
}

fn start_mock() -> MockGuard {
    let listener = TcpListener::bind("127.0.0.1:0").expect("监听");
    listener.set_nonblocking(true).expect("非阻塞");
    let addr = listener.local_addr().expect("addr");
    let stop = Arc::new(AtomicBool::new(false));
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let stop_bg = Arc::clone(&stop);
    let bodies_bg = Arc::clone(&bodies);
    let handle = std::thread::spawn(move || {
        while !stop_bg.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((stream, _)) => handle_conn(stream, &bodies_bg),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });
    MockGuard {
        stop,
        handle: Some(handle),
        addr,
        bodies,
    }
}

const EXT_JS: &str = r#"
export default function (pi) {
  pi.registerTool({
    name: "probe_custom", label: "ProbeCustom", description: "CUSTOM_DESC",
    promptSnippet: "  Custom\n   snippet ",
    promptGuidelines: [" custom rule ", "custom rule", ""],
    parameters: { type: "object", properties: { q: { type: "string" } } },
    async execute() { return { content: [{ type: "text", text: "CUSTOM_EXEC" }] }; },
  });
  pi.registerTool({
    name: "other_ext", label: "OtherExt", description: "OTHER_EXT_DESC",
    promptSnippet: "OTHER_EXT_SNIPPET",
    parameters: { type: "object", properties: {} },
    async execute() { return { content: [{ type: "text", text: "OTHER" }] }; },
  });
  pi.registerTool({
    name: "bash", label: "OverrideBash", description: "OVERRIDE_BASH_DESC",
    promptSnippet: "OVERRIDE_BASH_SNIPPET",
    parameters: { type: "object", properties: { customCmd: { type: "string" } }, required: ["customCmd"] },
    async execute() { return { content: [{ type: "text", text: "OVERRIDE_BASH_RAN" }] }; },
  });
}
"#;

struct Fixture {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    work: PathBuf,
    agent: PathBuf,
    sessions: PathBuf,
    ext: PathBuf,
}

fn fixture(port: u16) -> Fixture {
    let tmp = tempfile::tempdir().expect("临时目录");
    let root = tmp.path().to_path_buf();
    for sub in ["work", "agent", "sess", "home"] {
        std::fs::create_dir_all(root.join(sub)).expect("建目录");
    }
    let agent = root.join("agent");
    std::fs::write(
        agent.join("models.json"),
        json!({"providers":{"p":{"baseUrl":format!("http://127.0.0.1:{port}/v1"),"api":"openai-completions","apiKey":"K","models":[{"id":"m"}]}}})
            .to_string(),
    )
    .expect("models");
    std::fs::write(
        agent.join("settings.json"),
        r#"{"defaultProvider":"p","defaultModel":"m","quietStartup":true}"#,
    )
    .expect("settings");
    let ext = root.join("probe-ext.mjs");
    std::fs::write(&ext, EXT_JS).expect("扩展");
    Fixture {
        _tmp: tmp,
        work: root.join("work"),
        sessions: root.join("sess"),
        root,
        agent,
        ext,
    }
}

fn run(f: &Fixture, args: &[&str]) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_pi-rs"))
        .arg("--no-session")
        .args(args)
        .current_dir(&f.work)
        .env("HOME", f.root.join("home"))
        .env("PI_CODING_AGENT_DIR", &f.agent)
        .env("PI_CODING_AGENT_SESSION_DIR", &f.sessions)
        .env("PI_OFFLINE", "1")
        .env("NO_COLOR", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("启动 pi-rs");
    drop(child.stdin.take());
    let pid = child.id();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(child.wait_with_output());
    });
    match rx.recv_timeout(Duration::from_secs(20)) {
        Ok(r) => r.expect("子进程"),
        Err(e) => {
            let _ = Command::new("kill")
                .args(["-KILL", &pid.to_string()])
                .status();
            panic!("pi-rs 超时 pid={pid}: {e}");
        }
    }
}

fn last_request(mock: &MockGuard) -> Value {
    mock.bodies
        .lock()
        .expect("锁")
        .last()
        .cloned()
        .expect("应至少一次模型请求")
}

fn tool_list(body: &Value) -> Vec<(String, String, Vec<String>)> {
    body.get("tools")
        .and_then(Value::as_array)
        .expect("tools 数组")
        .iter()
        .map(|t| {
            let f = t.get("function").unwrap_or(t);
            let req = f
                .pointer("/parameters/required")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            (
                f.get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                f.get("description")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                req,
            )
        })
        .collect()
}

fn system_text(body: &Value) -> String {
    body.get("messages")
        .and_then(Value::as_array)
        .expect("messages")
        .iter()
        .filter(|m| {
            matches!(
                m.get("role").and_then(Value::as_str),
                Some("system" | "developer")
            )
        })
        .filter_map(|m| m.get("content").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join("\n")
}

fn section_text(sys: &str, name: &str) -> String {
    let open = format!("<{name}>\n");
    let close = format!("\n</{name}>");
    let i = sys
        .find(&open)
        .unwrap_or_else(|| panic!("缺 <{name}>：{sys}"))
        + open.len();
    let j = sys[i..].find(&close).map(|x| i + x).expect("闭合标签");
    sys[i..j].to_string()
}

fn tools_bullets(sys: &str) -> Vec<String> {
    section_text(sys, "tools")
        .lines()
        .filter(|line| line.starts_with("- "))
        .map(str::to_string)
        .collect()
}

#[test]
fn optional_builtin_tools_keep_cli_order_and_snippets() {
    let mock = start_mock();
    let f = fixture(mock.addr.port());
    let out = run(
        &f,
        &[
            "--no-extensions",
            "--tools",
            "read,grep,find,ls",
            "-p",
            "hi",
        ],
    );
    assert!(
        out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let body = last_request(&mock);
    let names: Vec<String> = tool_list(&body).into_iter().map(|t| t.0).collect();
    assert_eq!(
        names,
        vec!["read", "grep", "find", "ls"],
        "--tools 顺序决定工具顺序"
    );
    let bullets = tools_bullets(&system_text(&body));
    for expected in [
        "- read: Read file contents",
        "- grep: Search file contents for patterns (respects .gitignore)",
        "- find: Find files by glob pattern (respects .gitignore)",
        "- ls: List directory contents",
    ] {
        assert!(
            bullets.iter().any(|b| b == expected),
            "缺 bullet {expected}: {bullets:?}"
        );
    }
}

#[test]
fn extension_overrides_builtin_and_supplies_prompt_specs() {
    let mock = start_mock();
    let f = fixture(mock.addr.port());
    let ext_path = f.ext.to_string_lossy().to_string();
    let out = run(&f, &["-e", &ext_path, "-p", "hi"]);
    assert!(
        out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let body = last_request(&mock);
    let tools = tool_list(&body);
    let names: Vec<&str> = tools.iter().map(|t| t.0.as_str()).collect();
    assert_eq!(
        names,
        vec!["read", "bash", "edit", "write", "probe_custom", "other_ext"]
    );
    let bash = tools.iter().find(|t| t.0 == "bash").expect("bash 工具");
    assert_eq!(
        bash.1, "OVERRIDE_BASH_DESC",
        "同名扩展定义应覆盖内置 bash description"
    );
    assert_eq!(
        bash.2,
        vec!["customCmd"],
        "同名扩展定义应覆盖内置 bash 参数 schema"
    );

    let sys = system_text(&body);
    let bullets = tools_bullets(&sys);
    for expected in [
        "- bash: OVERRIDE_BASH_SNIPPET".to_string(),
        "- probe_custom: Custom snippet".to_string(),
        "- other_ext: OTHER_EXT_SNIPPET".to_string(),
    ] {
        assert!(
            bullets.contains(&expected),
            "缺扩展/覆盖 snippet {expected}: {bullets:?}"
        );
    }
    let rules = section_text(&sys, "rules");
    assert_eq!(
        rules
            .lines()
            .filter(|l| l.trim() == "- custom rule")
            .count(),
        1,
        "guideline 应 trim 去重：{rules}"
    );
    assert!(
        !rules.contains("PI_* environment variables"),
        "内置 bash 被覆盖后其 guideline 不应残留：{rules}"
    );
}

#[test]
fn extension_tools_respect_allowlist_and_denylist() {
    let mock = start_mock();
    let f = fixture(mock.addr.port());
    let ext_path = f.ext.to_string_lossy().to_string();

    let allow = run(
        &f,
        &["-e", &ext_path, "--tools", "probe_custom", "-p", "hi"],
    );
    assert!(
        allow.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&allow.stderr)
    );
    let body = last_request(&mock);
    let names: Vec<String> = tool_list(&body).into_iter().map(|t| t.0).collect();
    assert_eq!(
        names,
        vec!["probe_custom"],
        "--tools 非空时未列出的扩展工具不应激活"
    );
    assert_eq!(
        tools_bullets(&system_text(&body)),
        vec!["- probe_custom: Custom snippet"]
    );

    mock.bodies.lock().expect("锁").clear();
    let deny = run(
        &f,
        &[
            "-e",
            &ext_path,
            "--exclude-tools",
            "probe_custom",
            "-p",
            "hi",
        ],
    );
    assert!(deny.status.success());
    let body2 = last_request(&mock);
    let names2: Vec<String> = tool_list(&body2).into_iter().map(|t| t.0).collect();
    assert!(
        !names2.contains(&"probe_custom".to_string()),
        "--exclude-tools 同样过滤扩展工具：{names2:?}"
    );
    assert!(names2.contains(&"other_ext".to_string()));
}

#[test]
fn allow_deny_and_no_tools_precedence_match_ref() {
    let mock = start_mock();
    let f = fixture(mock.addr.port());
    let combo = run(
        &f,
        &[
            "--no-extensions",
            "--tools",
            "read,grep",
            "--exclude-tools",
            "grep",
            "-p",
            "hi",
        ],
    );
    assert!(combo.status.success());
    let names: Vec<String> = tool_list(&last_request(&mock))
        .into_iter()
        .map(|t| t.0)
        .collect();
    assert_eq!(
        names,
        vec!["read"],
        "--exclude-tools 在 --tools 之后仍要生效"
    );

    mock.bodies.lock().expect("锁").clear();
    let both = run(
        &f,
        &[
            "--no-extensions",
            "--no-tools",
            "--tools",
            "read",
            "-p",
            "hi",
        ],
    );
    assert!(both.status.success());
    let names2: Vec<String> = tool_list(&last_request(&mock))
        .into_iter()
        .map(|t| t.0)
        .collect();
    assert_eq!(
        names2,
        vec!["read"],
        "ref sdk.ts:264 options.tools 优先于 noTools"
    );
}

#[test]
fn override_without_prompt_snippet_hides_builtin_bullet_but_keeps_api_tool() {
    let mock = start_mock();
    let f = fixture(mock.addr.port());
    let ext = f.root.join("nosnip.mjs");
    std::fs::write(
        &ext,
        r#"export default function (pi) {
  pi.registerTool({
    name: "bash", label: "BashNoSnip", description: "NOSNIP_BASH_DESC",
    parameters: { type: "object", properties: {} },
    async execute() { return { content: [{ type: "text", text: "ok" }] }; },
  });
}
"#,
    )
    .expect("写无 snippet 覆盖扩展");
    let ext_str = ext.to_string_lossy().to_string();
    let out = run(&f, &["-e", &ext_str, "-p", "hi"]);
    assert!(
        out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let body = last_request(&mock);
    let bash_tools: Vec<_> = tool_list(&body)
        .into_iter()
        .filter(|t| t.0 == "bash")
        .collect();
    assert_eq!(bash_tools.len(), 1, "API 请求里 bash 定义只应有一份");
    assert_eq!(
        bash_tools[0].1, "NOSNIP_BASH_DESC",
        "API 工具定义应来自覆盖扩展"
    );
    let bullets = tools_bullets(&system_text(&body));
    assert!(
        !bullets.iter().any(|line| line.starts_with("- bash:")),
        "无 promptSnippet 的覆盖不应显示内置 bash bullet：{bullets:?}"
    );
}
