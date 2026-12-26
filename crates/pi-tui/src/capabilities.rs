//! 终端能力的**设置覆盖**（ref `settings-manager.ts:1190-1203` 的
//! `detectCapabilities` 入参：`terminal.images` / `terminal.trueColor` /
//! `terminal.hyperlinks`）。
//!
//! 这些覆盖来自 `settings.json`，与环境变量同级优先（覆盖优先于环境探测）。
//! 生命周期：**进程级**，由 CLI 在启动时（或设置变更后）单点写入，
//! 其余线程只读；用原子量保存，读写无锁、无撕裂。

use std::sync::atomic::{AtomicI8, AtomicU8, Ordering};

use crate::image::ImageProtocol;

/// `images` 覆盖的编码：0 = 未设置，1 = 关闭，2 = kitty，3 = iterm2。
static IMAGES: AtomicU8 = AtomicU8::new(0);
/// `hyperlinks` / `trueColor` 覆盖：-1 = 未设置，0 = 关，1 = 开。
static HYPERLINKS: AtomicI8 = AtomicI8::new(-1);
static TRUE_COLOR: AtomicI8 = AtomicI8::new(-1);

/// 写入设置覆盖（`None` = 该项未在设置里声明）。
pub fn set_overrides(
    images: Option<Option<ImageProtocol>>,
    hyperlinks: Option<bool>,
    true_color: Option<bool>,
) {
    IMAGES.store(
        match images {
            None => 0,
            Some(None) => 1,
            Some(Some(ImageProtocol::Kitty)) => 2,
            Some(Some(ImageProtocol::Iterm2)) => 3,
        },
        Ordering::Relaxed,
    );
    HYPERLINKS.store(
        match hyperlinks {
            None => -1,
            Some(false) => 0,
            Some(true) => 1,
        },
        Ordering::Relaxed,
    );
    TRUE_COLOR.store(
        match true_color {
            None => -1,
            Some(false) => 0,
            Some(true) => 1,
        },
        Ordering::Relaxed,
    );
}

/// 清空全部覆盖（测试用；生产路径只在设置变更时重新写入）。
pub fn clear_overrides() {
    set_overrides(None, None, None);
}

/// `images` 覆盖（外层 `None` = 未设置，内层 `None` = 强制关闭）。
#[must_use]
pub fn images_override() -> Option<Option<ImageProtocol>> {
    match IMAGES.load(Ordering::Relaxed) {
        0 => None,
        1 => Some(None),
        2 => Some(Some(ImageProtocol::Kitty)),
        3 => Some(Some(ImageProtocol::Iterm2)),
        _other => None,
    }
}

/// `hyperlinks` 覆盖。
#[must_use]
pub fn hyperlinks_override() -> Option<bool> {
    match HYPERLINKS.load(Ordering::Relaxed) {
        -1 => None,
        0 => Some(false),
        1 => Some(true),
        _other => None,
    }
}

/// `trueColor` 覆盖。
#[must_use]
pub fn true_color_override() -> Option<bool> {
    match TRUE_COLOR.load(Ordering::Relaxed) {
        -1 => None,
        0 => Some(false),
        1 => Some(true),
        _other => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 覆盖优先于环境探测：`PI_IMAGE_PROTOCOL=none` 时 `terminal.images=kitty` 仍然生效。
    #[test]
    fn overrides_win_over_environment() {
        clear_overrides();
        std::env::set_var("PI_IMAGE_PROTOCOL", "none");
        assert_eq!(crate::image::images_protocol(), None, "环境先关闭");

        set_overrides(Some(Some(ImageProtocol::Kitty)), Some(true), Some(false));
        assert_eq!(
            crate::image::images_protocol(),
            Some(ImageProtocol::Kitty),
            "设置覆盖应压过环境"
        );
        assert!(crate::style::hyperlinks_supported(), "hyperlinks 覆盖为开");
        assert!(!crate::style::truecolor_supported(), "trueColor 覆盖为关");

        // 强制关闭。
        set_overrides(Some(None), Some(false), None);
        assert_eq!(crate::image::images_protocol(), None);
        assert!(!crate::style::hyperlinks_supported());

        clear_overrides();
        std::env::remove_var("PI_IMAGE_PROTOCOL");
    }
}
