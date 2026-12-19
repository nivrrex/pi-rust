//! F336：stdout 管道被关闭时不得 panic（EPIPE）。
//!
//! Rust 运行时默认把 `SIGPIPE` 设为忽略，于是 `println!` 撞上 `EPIPE` 会 panic：
//! 真机复现 `pi-rs --version | head -1` → `failed printing to stdout: Broken pipe`。
//! 修复是在 `main` 开头把 `SIGPIPE` 复位成默认处置（进程被信号终止，shell 看到 141）。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "集成/单元测试允许直接 unwrap/expect/panic：失败即定位，生产代码由 lint-banned 与 workspace lints 约束"
)]
#![cfg(unix)]

use std::process::{Command, Stdio};

/// `SIGPIPE` 在 Linux/macOS 上都是 13。
const SIGPIPE: i32 = 13;

#[test]
fn version_does_not_panic_when_the_stdout_pipe_is_closed() {
    use std::os::unix::process::ExitStatusExt;

    // 读端在**子进程写之前**就关掉：任何写入都会立刻 EPIPE。
    let (reader, writer) = std::io::pipe().expect("创建管道");
    let child = Command::new(env!("CARGO_BIN_EXE_pi-rs"))
        .arg("--version")
        .stdout(Stdio::from(writer))
        .stderr(Stdio::piped())
        .spawn()
        .expect("pi-rs 可运行");
    drop(reader);

    let output = child.wait_with_output().expect("等待子进程");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !stderr.contains("panicked"),
        "管道关闭时不应 panic，实际 stderr：{stderr}"
    );
    // 要么还没写就被关（正常退出 0），要么被 SIGPIPE 终止；两者都不是 panic（101）。
    let status = output.status;
    assert!(
        status.success() || status.signal() == Some(SIGPIPE),
        "应以成功或被 SIGPIPE 终止收场，实际：{status:?}（stderr：{stderr}）"
    );
}
