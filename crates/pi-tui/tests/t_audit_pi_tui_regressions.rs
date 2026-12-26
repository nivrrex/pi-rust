//! 全量审计 pi-tui 回归用例：自定义主题、fullscreen 设置、ANSI 搜索/选择、
//! 粘贴 CSI-u 解码/撤销、模糊匹配数字前缀换位。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "集成/单元测试允许直接 unwrap/expect/panic：失败即定位，生产代码由 lint-banned 与 workspace lints 约束"
)]

use pi_tui::alt_screen::{compose, AltScreen, ScrollbarMode};
use pi_tui::{apply, theme, StyledFrame, TranscriptItem, TuiEvent, TuiState};

fn base(lines: &[&str]) -> StyledFrame {
    StyledFrame {
        lines: lines.iter().map(|line| (*line).to_string()).collect(),
        styles: vec![None; lines.len()],
        spans: vec![Vec::new(); lines.len()],
    }
}

#[test]
fn custom_theme_is_used_by_render_all() {
    let tmp = tempfile::tempdir().expect("tmp");
    let path = tmp.path().join("audit-red.json");
    std::fs::write(
        &path,
        r##"{"name":"audit-red","colors":{"text":"#ff0000","border":"#00ff00"}}"##,
    )
    .expect("write theme");
    let theme = theme::Theme::from_file(&path).expect("load theme");
    theme::register_custom(vec![theme]);
    let mut state = TuiState::new("0.87.1", "/tmp", "");
    state.theme_name = "audit-red".to_string();
    state
        .transcript
        .push(TranscriptItem::User("hello".to_string()));
    let mut cache = pi_tui::RenderCache::new();
    let frame = pi_tui::render_all_marker_cached_styled(&state, 60, 20, &mut cache);
    let has_red = frame
        .styles
        .iter()
        .flatten()
        .any(|style| style.fg == Some((0xff, 0, 0)))
        || frame
            .spans
            .iter()
            .flatten()
            .any(|span| span.style.fg == Some((0xff, 0, 0)));
    assert!(has_red, "自定义主题的 text 前景色应进入渲染样式");
}

#[test]
fn scrollbar_mode_hidden_and_always_are_observed() {
    let mut lines: Vec<String> = (0..10).map(|i| format!("line{i}")).collect();
    lines.push("chrome0".to_string());
    lines.push("chrome1".to_string());
    let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
    let hidden = AltScreen {
        scrollbar: true,
        scrollbar_mode: ScrollbarMode::Hidden,
        ..AltScreen::default()
    };
    let frame = compose(base(&refs), &[], &[], None, &[], 8, 30, 2, &hidden);
    assert!(
        frame
            .frame
            .lines
            .iter()
            .all(|line| !line.contains('│') && !line.contains('█')),
        "hidden 不应绘制滚动条：{:?}",
        frame.frame.lines
    );

    let always = AltScreen {
        scrollbar: false,
        scrollbar_mode: ScrollbarMode::Always,
        ..AltScreen::default()
    };
    let short = ["a", "b", "chrome0", "chrome1"];
    let frame = compose(base(&short), &[], &[], None, &[], 6, 20, 2, &always);
    assert!(
        frame
            .frame
            .lines
            .iter()
            .any(|line| line.contains('█') || line.contains('│')),
        "always 即使在内容不溢出时也应显示滚动条：{:?}",
        frame.frame.lines
    );
}

#[test]
fn copy_on_select_false_suppresses_copy_result() {
    let mut alt = AltScreen {
        document: vec!["alpha beta".to_string()],
        copy_on_select: false,
        ..AltScreen::default()
    };
    alt.begin_selection(0, 0);
    alt.drag_selection(0, 5);
    assert_eq!(alt.selection_text().as_deref(), Some("alpha"));
    assert!(!alt.finish_selection());
    alt.copy_on_select = true;
    alt.begin_selection(0, 0);
    alt.drag_selection(0, 5);
    assert!(alt.finish_selection());
}

#[test]
fn unicode_case_folding_search_does_not_panic_and_uses_visible_columns() {
    let document = vec!["İ".to_string()];
    let mut alt = AltScreen::default();
    alt.toggle_search();
    alt.search_push('i', &document);
    assert!(alt.search_status().is_some());
}

#[test]
fn ansi_search_selection_and_scrollbar_use_plain_text_offsets() {
    let raw = "\u{1b}[31m中文abc\u{1b}[0m";
    let lines = [
        raw.to_string(),
        "filler".to_string(),
        "chrome0".to_string(),
        "chrome1".to_string(),
    ];
    let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
    let mut alt = AltScreen {
        scrollbar: false,
        document: lines[..2].to_vec(),
        ..AltScreen::default()
    };
    alt.toggle_search();
    for ch in "abc".chars() {
        alt.search_push(
            ch,
            &refs.iter().map(|s| (*s).to_string()).collect::<Vec<_>>(),
        );
    }
    let matched = alt
        .search
        .as_ref()
        .and_then(|s| s.matches.first())
        .copied()
        .expect("命中");
    assert_eq!((matched.start, matched.end), (4, 7), "中文双宽占 4 列");
    let frame = compose(base(&refs), &[], &[], None, &[], 6, 30, 2, &alt);
    assert!(
        frame.frame.spans[0]
            .iter()
            .any(|span| span.style.underline && span.start == 6 && span.end == 9),
        "搜索 span 应是纯文本字节偏移 6..9：{:?}",
        frame.frame.spans[0]
    );

    alt.close_search();
    alt.begin_selection(0, 0);
    alt.drag_selection(0, 7);
    assert_eq!(alt.selection_text().as_deref(), Some("中文abc"));
    let frame = compose(base(&refs), &[], &[], None, &[], 6, 30, 2, &alt);
    assert!(
        frame.frame.spans[0]
            .iter()
            .any(|span| span.style.inverse && span.start == 0 && span.end == 9),
        "选择 span 应是纯文本字节 0..9：{:?}",
        frame.frame.spans[0]
    );

    // 滚动条覆盖最右列不能拆坏 SGR/OSC 转义序列。
    let ansi_line = "\u{1b}[31mhello-world-very-long-line\u{1b}[0m";
    let doc = vec![ansi_line.to_string(); 10];
    let mut with_chrome = doc.clone();
    with_chrome.push("chrome0".to_string());
    with_chrome.push("chrome1".to_string());
    let refs: Vec<&str> = with_chrome.iter().map(String::as_str).collect();
    let mut alt = AltScreen {
        scrollbar: true,
        scrollbar_mode: ScrollbarMode::Auto,
        ..AltScreen::default()
    };
    alt.document_len = 10;
    alt.viewport_height = 6;
    let frame = compose(base(&refs), &[], &[], None, &[], 8, 16, 2, &alt);
    for line in frame.frame.lines.iter().take(6) {
        assert!(
            !line.contains("\u{1b}[31m\u{1b}[3m"),
            "转义序列被拆坏：{line:?}"
        );
    }
    assert!(
        frame
            .frame
            .lines
            .iter()
            .take(6)
            .any(|line| line.contains('│') || line.contains('█')),
        "应画出滚动条"
    );
}

#[test]
fn paste_decodes_csi_u_newline_and_is_undoable() {
    let mut state = TuiState::new("0.87.1", "/tmp", "");
    apply(&mut state, TuiEvent::Char('x'));
    apply(&mut state, TuiEvent::Paste("a\u{1b}[106;5ub".to_string()));
    assert_eq!(state.input, "xa\nb");
    apply(&mut state, TuiEvent::Undo);
    assert_eq!(state.input, "x", "粘贴后撤销应回到粘贴前状态");
}

#[test]
fn paste_path_after_word_gets_leading_space() {
    let mut state = TuiState::new("0.87.1", "/tmp", "");
    for ch in "cat".chars() {
        apply(&mut state, TuiEvent::Char(ch));
    }
    apply(&mut state, TuiEvent::Paste("/tmp/x".to_string()));
    assert_eq!(state.input, "cat /tmp/x");
}

#[test]
fn fuzzy_swap_handles_numeric_prefix() {
    assert!(pi_tui::fuzzy::fuzzy_match("4gpt", "gpt4").matches);
    let out = pi_tui::fuzzy::fuzzy_filter(&["gpt-4o", "gpt4"], "4gpt", |item| (*item).to_string());
    assert_eq!(out.first(), Some(&"gpt4"));
}
