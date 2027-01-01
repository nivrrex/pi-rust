//! 启动期 `--session <path>` 的 missing-cwd 确认框。
//!
//! 上游 `main.ts:660-691` + `core/session-cwd.ts:41`：显式会话文件头里的 `cwd`
//! 不存在时，交互模式先用 `showStartupSelector` 显示
//! `formatMissingSessionCwdPrompt`，选项为 `Continue` / `Cancel`：
//! - `Continue` 返回 `fallbackCwd`（当前进程 cwd），继续打开原会话文件；
//! - `Cancel`（含 Esc / Ctrl+C）返回 `undefined`，上游 `process.exit(0)` 静默退出；
//! - print/json/rpc 不走这里，仍直接报错退出 1。

use std::io::Write as _;

use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::{cursor, execute, terminal};

use crate::tui::TerminalGuard;

/// 上游 `formatMissingSessionCwdPrompt`（`core/session-cwd.ts:40-42`）的原文。
#[must_use]
pub fn format_missing_session_cwd_prompt(session_cwd: &str, fallback_cwd: &str) -> String {
    format!(
        "cwd from session file does not exist\n{session_cwd}\n\ncontinue in current cwd\n{fallback_cwd}"
    )
}

/// 启动确认框结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartupSelectorChoice {
    Continue,
    Cancel,
}

/// 选择器纯状态：初始选中 `Continue`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StartupSelectorState {
    selected: usize,
}

impl Default for StartupSelectorState {
    fn default() -> Self {
        Self::new()
    }
}

impl StartupSelectorState {
    pub const OPTIONS: [&'static str; 2] = ["Continue", "Cancel"];

    #[must_use]
    pub fn new() -> Self {
        Self { selected: 0 }
    }

    #[must_use]
    pub fn selected(&self) -> usize {
        self.selected
    }

    #[must_use]
    pub fn selected_label(&self) -> &'static str {
        Self::OPTIONS[self.selected]
    }

    pub fn move_up(&mut self) {
        self.selected = self.selected.saturating_sub(1);
    }

    pub fn move_down(&mut self) {
        self.selected = (self.selected + 1).min(Self::OPTIONS.len() - 1);
    }

    /// 处理一次按键；引用上游 `extension-selector.ts:76-93`：
    /// 上/下（含 k/j）、Enter 确认、Esc/Ctrl+C 取消、忽略 key-up。
    pub fn handle_key(&mut self, key: KeyEvent) -> Option<StartupSelectorChoice> {
        if key.kind != KeyEventKind::Press {
            return None;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL)
            && matches!(key.code, KeyCode::Char('c' | 'C'))
        {
            return Some(StartupSelectorChoice::Cancel);
        }
        if key.modifiers.contains(KeyModifiers::CONTROL)
            || key.modifiers.contains(KeyModifiers::ALT)
        {
            return None;
        }
        match key.code {
            KeyCode::Esc => Some(StartupSelectorChoice::Cancel),
            KeyCode::Up | KeyCode::Char('k') => {
                self.move_up();
                None
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.move_down();
                None
            }
            KeyCode::Enter | KeyCode::Char('\r') | KeyCode::Char('\n') => {
                Some(if self.selected == 0 {
                    StartupSelectorChoice::Continue
                } else {
                    StartupSelectorChoice::Cancel
                })
            }
            _other => None,
        }
    }

    /// 生成与上游 `ExtensionSelectorComponent` 对应的纯文本行（无 ANSI）。
    #[must_use]
    pub fn render_lines(&self, session_cwd: &str, fallback_cwd: &str, width: usize) -> Vec<String> {
        let border = "─".repeat(width.max(20));
        let title = format_missing_session_cwd_prompt(session_cwd, fallback_cwd);
        let mut lines = vec![border.clone(), String::new()];
        for line in title.split('\n') {
            if line.is_empty() {
                lines.push(String::new());
            } else {
                lines.push(format!(" {line}"));
            }
        }
        lines.push(String::new());
        for (index, label) in Self::OPTIONS.iter().enumerate() {
            if index == self.selected {
                lines.push(format!(" → {label}"));
            } else {
                lines.push(format!("   {label}"));
            }
        }
        lines.push(String::new());
        lines.push(" ↑↓ navigate  enter select  esc cancel".to_string());
        lines.push(border);
        lines
    }
}

fn render_prompt(
    state: &StartupSelectorState,
    session_cwd: &str,
    fallback_cwd: &str,
) -> std::io::Result<()> {
    let width = terminal::size()
        .map(|(cols, _rows)| usize::from(cols))
        .unwrap_or(80);
    let lines = state.render_lines(session_cwd, fallback_cwd, width);
    let mut out = std::io::stdout();
    execute!(
        out,
        terminal::Clear(terminal::ClearType::All),
        cursor::MoveTo(0, 0)
    )?;
    for line in lines {
        writeln!(out, "{line}")?;
    }
    out.flush()
}

fn clear_prompt() -> std::io::Result<()> {
    let mut out = std::io::stdout();
    execute!(
        out,
        terminal::Clear(terminal::ClearType::All),
        cursor::MoveTo(0, 0)
    )?;
    out.flush()
}

/// 在真实终端显示 missing-cwd Continue/Cancel 选择器。
///
/// raw mode 与光标由 `TerminalGuard` 统一恢复；任何提前 return 也由它的 `Drop` 覆盖。
pub fn prompt_missing_session_cwd(
    session_cwd: &str,
    fallback_cwd: &str,
) -> std::io::Result<StartupSelectorChoice> {
    let mut guard = TerminalGuard::new_startup_prompt()?;
    let result = run_prompt(session_cwd, fallback_cwd);
    let _ = clear_prompt();
    guard.restore();
    result
}

fn run_prompt(session_cwd: &str, fallback_cwd: &str) -> std::io::Result<StartupSelectorChoice> {
    let mut state = StartupSelectorState::new();
    render_prompt(&state, session_cwd, fallback_cwd)?;
    loop {
        match event::read()? {
            Event::Key(key) => {
                if let Some(choice) = state.handle_key(key) {
                    return Ok(choice);
                }
                render_prompt(&state, session_cwd, fallback_cwd)?;
            }
            Event::Resize(_cols, _rows) => {
                render_prompt(&state, session_cwd, fallback_cwd)?;
            }
            _other => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{format_missing_session_cwd_prompt, StartupSelectorChoice, StartupSelectorState};
    use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

    fn key(code: KeyCode, modifiers: KeyModifiers, kind: KeyEventKind) -> KeyEvent {
        KeyEvent::new_with_kind(code, modifiers, kind)
    }

    #[test]
    fn prompt_text_matches_ref() {
        assert_eq!(
            format_missing_session_cwd_prompt("/gone/dir", "/now/here"),
            "cwd from session file does not exist\n/gone/dir\n\ncontinue in current cwd\n/now/here"
        );
    }

    #[test]
    fn initial_enter_continues_and_release_is_ignored() {
        let mut state = StartupSelectorState::new();
        assert_eq!(state.selected_label(), "Continue");
        assert_eq!(
            state.handle_key(key(
                KeyCode::Enter,
                KeyModifiers::NONE,
                KeyEventKind::Release
            )),
            None
        );
        assert_eq!(state.selected_label(), "Continue");
        assert_eq!(
            state.handle_key(key(KeyCode::Enter, KeyModifiers::NONE, KeyEventKind::Press)),
            Some(StartupSelectorChoice::Continue)
        );
    }

    #[test]
    fn navigation_selects_cancel_and_clamps() {
        let mut state = StartupSelectorState::new();
        state.handle_key(key(KeyCode::Up, KeyModifiers::NONE, KeyEventKind::Press));
        assert_eq!(state.selected_label(), "Continue");
        state.handle_key(key(KeyCode::Down, KeyModifiers::NONE, KeyEventKind::Press));
        state.handle_key(key(
            KeyCode::Char('j'),
            KeyModifiers::NONE,
            KeyEventKind::Press,
        ));
        assert_eq!(state.selected_label(), "Cancel");
        assert_eq!(
            state.handle_key(key(KeyCode::Enter, KeyModifiers::NONE, KeyEventKind::Press)),
            Some(StartupSelectorChoice::Cancel)
        );
        let mut state = StartupSelectorState::new();
        state.handle_key(key(
            KeyCode::Char('j'),
            KeyModifiers::NONE,
            KeyEventKind::Press,
        ));
        state.handle_key(key(
            KeyCode::Char('k'),
            KeyModifiers::NONE,
            KeyEventKind::Press,
        ));
        assert_eq!(state.selected_label(), "Continue");
    }

    #[test]
    fn escape_and_ctrl_c_cancel() {
        let mut state = StartupSelectorState::new();
        assert_eq!(
            state.handle_key(key(KeyCode::Esc, KeyModifiers::NONE, KeyEventKind::Press)),
            Some(StartupSelectorChoice::Cancel)
        );
        let mut state = StartupSelectorState::new();
        assert_eq!(
            state.handle_key(key(
                KeyCode::Char('c'),
                KeyModifiers::CONTROL,
                KeyEventKind::Press
            )),
            Some(StartupSelectorChoice::Cancel)
        );
    }

    #[test]
    fn render_marks_selected_option_and_contains_prompt() {
        let mut state = StartupSelectorState::new();
        let lines = state.render_lines("/gone/cwd", "/now/cwd", 60);
        let joined = lines.join("\n");
        assert!(joined.contains("cwd from session file does not exist"));
        assert!(joined.contains("/gone/cwd"));
        assert!(joined.contains("continue in current cwd"));
        assert!(joined.contains("/now/cwd"));
        assert!(joined.contains("→ Continue"));
        assert!(joined.contains("   Cancel"));
        state.move_down();
        let lines = state.render_lines("/gone/cwd", "/now/cwd", 60);
        let joined = lines.join("\n");
        assert!(joined.contains("   Continue"));
        assert!(joined.contains("→ Cancel"));
    }
}
