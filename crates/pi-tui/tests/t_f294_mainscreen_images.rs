//! F294：主屏（非 fullscreen）Kitty 图片的差分区间扩展与删除。
//!
//! ref `tui-main-screen.ts:207-244`：
//! - 图片块占据 `r=` 行（其余是空行），文本 diff 只会命中最上面一行 ⇒ 必须把变化区间
//!   扩到整块，否则图片被截断；
//! - 重画前要显式 `d=I` 删除上一帧的图片 id（清理文本不会擦掉终端侧像素）。
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "集成/单元测试允许直接 unwrap/expect/panic：失败即定位，生产代码由 lint-banned 与 workspace lints 约束"
)]

use pi_tui::diff::{diff_render_with_cursor_styled, DiffState};

fn image_line(id: u32, rows: u32) -> String {
    format!("\u{1b}_Ga=T,f=100,q=2,i={id},c=3,r={rows};AAAA\u{1b}\\")
}

#[test]
fn unchanged_image_block_is_not_redrawn() {
    let mut state = DiffState::new();
    let mut lines = vec!["a".to_string(), image_line(42, 3)];
    for _ in 1..3 {
        lines.push(String::new());
    }
    lines.push("d".to_string());
    let styles = vec![None; lines.len()];
    let spans = vec![Vec::new(); lines.len()];
    let (first, _) =
        diff_render_with_cursor_styled(&mut state, &lines, &styles, &spans, 20, 10).unwrap();
    assert!(first.contains("i=42"), "首帧应画出图片序列");
    let (second, _) =
        diff_render_with_cursor_styled(&mut state, &lines, &styles, &spans, 20, 10).unwrap();
    assert!(
        !second.contains("d,d=I"),
        "没有变化时不应删除图片：{second:?}"
    );
}

#[test]
fn changing_a_line_above_the_image_deletes_and_repaints_the_block() {
    let mut state = DiffState::new();
    let mut lines = vec!["a".to_string(), image_line(43, 3)];
    for _ in 1..3 {
        lines.push(String::new());
    }
    lines.push("d".to_string());
    let mut styles = vec![None; lines.len()];
    let mut spans = vec![Vec::new(); lines.len()];
    diff_render_with_cursor_styled(&mut state, &lines, &styles, &spans, 20, 10).unwrap();

    // 图片**上方**一行变化：区间必须扩到整块，并删除旧图片。
    lines[0] = "A".to_string();
    styles[0] = None;
    spans[0] = Vec::new();
    let (second, _) =
        diff_render_with_cursor_styled(&mut state, &lines, &styles, &spans, 20, 10).unwrap();
    assert!(
        second.contains("\u{1b}_Ga=d,d=I,i=43,q=2"),
        "重画图片块前应删除旧图片：{second:?}"
    );
    assert!(second.contains("i=43"), "并重画图片序列：{second:?}");
}

#[test]
fn image_scrolled_out_of_the_buffer_is_deleted() {
    let mut state = DiffState::new();
    let mut lines = vec!["a".to_string(), image_line(44, 2)];
    lines.push(String::new());
    for index in 0..8 {
        lines.push(format!("l{index}"));
    }
    let styles = vec![None; lines.len()];
    let spans = vec![Vec::new(); lines.len()];
    diff_render_with_cursor_styled(&mut state, &lines, &styles, &spans, 20, 6).unwrap();

    // 图片被整块移除（例如工具块被折叠）：必须删掉终端侧像素。
    let trimmed: Vec<String> = lines
        .iter()
        .enumerate()
        .filter(|(index, _line)| *index != 1 && *index != 2)
        .map(|(_index, line)| line.clone())
        .collect();
    let styles = vec![None; trimmed.len()];
    let spans = vec![Vec::new(); trimmed.len()];
    let (second, _) =
        diff_render_with_cursor_styled(&mut state, &trimmed, &styles, &spans, 20, 6).unwrap();
    assert!(
        second.contains("\u{1b}_Ga=d,d=I,i=44,q=2"),
        "图片消失后应发送删除序列：{second:?}"
    );
}
