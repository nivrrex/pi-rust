//! F455：宿主向扩展进程注入 `PI_SUBAGENT_PI_BIN`（未显式设置时指向当前 pi-rs 可执行文件）。
//!
//! 背景：`pi-subagent` 的 `resolvePiCommand()` 用 `process.execPath`/`argv[1]` 推断当前
//! pi 可执行体；pi-rs 的扩展宿主是 `node …/runner.mjs`（不以 `.js` 结尾）⇒ 退化到
//! 直接 spawn node 当子进程命令，子代理起不来。该扩展支持 `PI_SUBAGENT_PI_BIN` 覆盖。

use std::path::Path;
use std::process::Command;

fn node_path() -> Option<std::path::PathBuf> {
    let output = Command::new("sh")
        .arg("-c")
        .arg("command -v node")
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!text.is_empty()).then(|| std::path::PathBuf::from(text))
}

fn repo_root() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn install_probe(agent: &Path) {
    let target = agent.join("extensions/env-probe");
    std::fs::create_dir_all(&target).expect("建目录");
    let body =
        std::fs::read_to_string(repo_root().join("tools/ext-host/fixtures/env-probe-ext.mjs"))
            .expect("读 fixture");
    std::fs::write(target.join("index.mjs"), body).expect("写扩展");
}

#[test]
fn subagent_pi_bin_env_is_injected() {
    let Some(node) = node_path() else {
        eprintln!("跳过：本机没有 node");
        return;
    };
    std::env::remove_var("PI_SUBAGENT_PI_BIN");
    let agent = tempfile::tempdir().expect("agent");
    install_probe(agent.path());
    std::env::set_var("PI_CODING_AGENT_DIR", agent.path());
    std::env::set_var("PI_NODE", node);
    let cwd = std::env::current_dir().expect("cwd");
    pi_cli::ext_tools::configure_ctx(&cwd, "tui", true);
    let _tools = pi_cli::print_mode::default_tools(&pi_cli::args::Args::default());
    pi_cli::ext_tools::reload_host(agent.path(), &cwd).expect("重启宿主");

    let back = pi_cli::ext_tools::emit_session_before_tree(Some("t"), Some("f"));
    let raw = back.summary.expect("探针应返回载荷");
    let value: serde_json::Value = serde_json::from_str(&raw).expect("解析载荷");
    let seen = value
        .get("piBin")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    let exe = std::env::current_exe().expect("current_exe");
    assert_eq!(
        std::path::Path::new(seen),
        exe.as_path(),
        "扩展进程应看到 PI_SUBAGENT_PI_BIN=当前可执行文件，实际 {seen:?}"
    );
}
