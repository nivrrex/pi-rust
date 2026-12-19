//! 子命令未实现时的**显式拒绝**（上游 `pi install …` 这类分发只看第一个原始参数，
//! ref `package-manager-cli.ts:375-385`）。
//!
//! 改前 `pi-rs install foo` 会把 `install foo` 当成**用户消息**发给模型——静默的语义错位。
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "集成/单元测试允许直接 unwrap/expect/panic：失败即定位，生产代码由 lint-banned 与 workspace lints 约束"
)]

use std::process::{Command, Stdio};

/// 隔离环境：不加载用户已装扩展（否则会连远程 relay）。
fn run(args: &[&str]) -> (i32, String) {
    let tmp = tempfile::tempdir().expect("临时目录");
    let agent = tmp.path().join("agent");
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&agent).expect("建 agent 目录");
    std::fs::create_dir_all(&home).expect("建 home");
    let output = Command::new(env!("CARGO_BIN_EXE_pi-rs"))
        .args(args)
        .current_dir(&home)
        .env("PI_CODING_AGENT_DIR", &agent)
        .env("HOME", &home)
        .env("PI_OFFLINE", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .expect("pi-rs 可运行");
    let code = output.status.code().unwrap_or(-1);
    (code, String::from_utf8_lossy(&output.stderr).to_string())
}

#[test]
fn known_subcommands_are_rejected_with_exit_one() {
    for name in [
        "install",
        "remove",
        "uninstall",
        "update",
        "list",
        "config",
        "auth",
    ] {
        let (code, stderr) = run(&[name]);
        assert_eq!(code, 1, "`pi-rs {name}` 应以 1 退出");
        assert!(
            stderr.contains(&format!("不支持的子命令：{name}")),
            "`pi-rs {name}` 应明确报不支持的子命令：{stderr}"
        );
    }
}

/// 只有当它是**第一个原始参数**时才算子命令：`pi-rs -p install` 里的 `install`
/// 是消息（与 ref 的 `args[0]` 判定同条件），不应触发子命令拒绝。
#[test]
fn subcommand_name_after_a_flag_is_treated_as_a_message() {
    let (_code, stderr) = run(&["-p", "install"]);
    // 判别依据是**文案**而不是退出码：空配置下走消息路径会因
    // `No models available` 也退出 1（那是另一条错误路径）。
    assert!(
        !stderr.contains("不支持的子命令"),
        "`-p install` 不应出现子命令拒绝文案：{stderr}"
    );
    assert!(
        stderr.contains("No models available"),
        "`-p install` 应走消息路径（空配置下报无可用模型）：{stderr}"
    );
}
