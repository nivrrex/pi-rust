//! F501：Kitty CSI-u / modifyOtherKeys 可打印字符解码对齐 ref。
//!
//! ref `packages/tui/src/keys.ts:1333-1400`：
//! - `decodeKittyPrintable`：仅允许 Shift / CapsLock / NumLock 修饰位；Shift 且有 `shiftedKey` 时优先取
//!   `shiftedKey`；过 `KITTY_FUNCTIONAL_KEY_EQUIVALENTS` 后 codepoint < 32 或非法则丢弃。
//! - `decodeModifyOtherKeysPrintable`：`CSI 27;<mod>;<cp>~` 仅允许 Shift 与锁定位。
//! - `components/editor.ts:977-986`：键绑定匹配和 shift+space 之后调 `decodePrintableKey` 插入文本。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "集成测试允许直接 unwrap/expect/panic：失败即定位，生产代码由 lint-banned 与 workspace lints 约束"
)]

use pi_cli::tui::map_key_sequence;
use pi_tui::input::decode_printable_key;
use pi_tui::TuiEvent;

#[test]
fn decode_printable_key_matches_ref_oracle_values() {
    let cases: &[(&str, Option<&str>)] = &[
        ("\u{1b}[233u", Some("é")),
        ("\u{1b}[1089u", Some("с")),
        ("\u{1b}[97:65;2u", Some("A")),
        ("\u{1b}[97;2u", Some("a")),
        ("\u{1b}[65;2u", Some("A")),
        ("\u{1b}[59:58;2u", Some(":")),
        ("\u{1b}[32;2u", Some(" ")),
        ("\u{1b}[27;3u", None),          // alt+escape
        ("\u{1b}[97:65:97;5u", None),    // ctrl+a
        ("\u{1b}[0u", None),             // 控制码 <32
        ("\u{1b}[1114112u", None),       // 超 Unicode 上限
        ("\u{1b}[57409u", Some(".")),    // KP decimal
        ("\u{1b}[57413u", Some("+")),    // KP add
        ("\u{1b}[57415u", Some("=")),    // KP equal
        ("\u{1b}[57417u", None),         // KP left -> 方向功能码 <32
        ("\u{1b}[27;2;233~", Some("é")), // modifyOtherKeys shift+é
        ("\u{1b}[27;5;233~", None),      // modifyOtherKeys ctrl+é
        ("\u{1b}[?0u", None),            // kitty flags 应答不是按键
        ("\u{1b}[97;9u", None),          // super+a 不接受
    ];
    for (seq, expected) in cases {
        assert_eq!(
            decode_printable_key(seq).as_deref(),
            *expected,
            "decode_printable_key({seq:?}) 与 ref 不一致"
        );
    }
}

#[test]
fn unbound_kitty_printable_sequences_insert_char_and_bound_keys_still_win() {
    for (seq, ch) in [
        ("\u{1b}[233u", 'é'),
        ("\u{1b}[1089u", 'с'),
        ("\u{1b}[97:65;2u", 'A'),
        ("\u{1b}[65;2u", 'A'),
        ("\u{1b}[32;2u", ' '),
        ("\u{1b}[27;2;233~", 'é'),
    ] {
        assert_eq!(
            map_key_sequence(seq),
            Some(TuiEvent::Char(ch)),
            "编辑器应把 {seq:?} 插入为字符 {ch:?}"
        );
    }

    // 已绑定的组合键优先：ctrl+a 仍是光标行首，ctrl+w 仍是删词，shift+enter 仍是换行。
    assert_eq!(map_key_sequence("\u{1b}[97;5u"), Some(TuiEvent::LineStart));
    assert_eq!(
        map_key_sequence("\u{1b}[119;5u"),
        Some(TuiEvent::DeleteWordBackward)
    );
    assert_eq!(map_key_sequence("\u{1b}[13;2u"), Some(TuiEvent::Newline));
    // 未绑定的修饰组合不得插入字符。
    assert_eq!(map_key_sequence("\u{1b}[97;3u"), None);
}
