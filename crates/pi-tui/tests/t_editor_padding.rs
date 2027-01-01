//! `settings.editorPaddingX`（ref `editor.ts:518-560`）：左右内边距、折行宽度与光标列。
use pi_tui::{
    display_width_ansi, editor_layout_padding, editor_layout_width_with_padding,
    editor_layout_with_padding, render_all_marker, TuiState,
};

#[test]
fn editor_padding_clamps_and_changes_layout_width() {
    assert_eq!(editor_layout_padding(20, 2), 2);
    assert_eq!(
        editor_layout_padding(5, 10),
        2,
        "min(padding, floor((width-1)/2))"
    );
    assert_eq!(editor_layout_width_with_padding(20, 2), 16);
    assert_eq!(editor_layout_width_with_padding(20, 0), 19);
    assert_eq!(editor_layout_width_with_padding(5, 10), 1);
}

#[test]
fn rendered_editor_lines_are_indented_padded_and_cursor_shifted() {
    let mut state = TuiState::new("0.87.1", "/tmp/w", "0.0%/128k (auto)");
    state.input = "abc".to_string();
    state.cursor = 3;
    state.editor_padding_x = 2;
    let layout = editor_layout_with_padding("abc", 3, 20, 24, 2);
    assert_eq!(layout.lines[0].text, "abc");
    assert_eq!(layout.lines[0].cursor_col, Some(3));

    let lines = render_all_marker(&state, 20, 24);
    let line = lines
        .iter()
        .find(|line| line.contains("abc"))
        .expect("应渲染编辑器行");
    assert!(
        line.contains(pi_tui::diff::CURSOR_MARKER),
        "应有软件光标标记：{line:?}"
    );
    let (before, _) = line
        .split_once(pi_tui::diff::CURSOR_MARKER)
        .expect("标记位置");
    let stripped = pi_tui::strip_ansi(before);
    assert_eq!(
        display_width_ansi(before),
        5,
        "光标应在 leftPadding(2)+abc(3) 之后：{stripped:?}"
    );
    assert!(stripped.starts_with("  abc"), "{stripped:?}");
}
