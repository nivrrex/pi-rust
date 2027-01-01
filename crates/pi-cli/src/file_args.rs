//! `@file` 位置参数的处理（ref `cli/file-processor.ts:23-90`）。
//!
//! 行为要点（逐条对齐上游）：
//! - 不存在的文件：`File not found: <绝对路径>`（上游打印后 `process.exit(1)`）；
//! - **空文件跳过**（`:41-45`）；
//! - 图片（按扩展名识别）走 `processImage`，`autoResizeImages: false`（`main.ts:222`）——
//!   CLI 阶段先只做格式归一，真正的缩放留到组装 prompt 时按设置决定；
//! - 图片成功：把图片块收集进 `images`，文本侧写 `<file name="绝对路径">提示</file>\n`，
//!   没有提示时写 `<file name="绝对路径"></file>\n`（注意：**内容里不带换行**，与文本文件不同）；
//! - 图片失败：只把失败信息写进 `<file name="绝对路径">消息</file>\n`，不收集图片；
//! - 文本文件：`<file name="绝对路径">\n内容\n</file>\n`（剥 BOM）。

/// `@file` 的处理结果。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CollectedFiles {
    /// 拼进 prompt 的文本（`<file>` 包裹）。
    pub text: String,
    /// 图片附件（`(base64, mime)`），顺序与命令行一致。
    pub images: Vec<(String, String)>,
}

/// 处理 `@file` 参数。`cwd` 用于解析相对路径。
///
/// # Errors
/// 文件不存在或文本文件读不出来时返回错误消息（调用方打印后退出 1）。
pub fn collect_file_args(
    files: &[String],
    cwd: &std::path::Path,
) -> Result<CollectedFiles, String> {
    let mut collected = CollectedFiles::default();
    for name in files {
        let path = if std::path::Path::new(name).is_absolute() {
            std::path::PathBuf::from(name)
        } else {
            cwd.join(name)
        };
        // `access()` 对齐：存在但不可读也走同一个错误分支。
        if !path.is_file() {
            return Err(format!("File not found: {}", path.display()));
        }
        // 空文件跳过（`:41-45`）。
        let Ok(metadata) = std::fs::metadata(&path) else {
            return Err(format!("File not found: {}", path.display()));
        };
        if metadata.len() == 0 {
            continue;
        }
        let name = path.display().to_string();

        if let Some(mime_type) = pi_core::tools::read::detect_image_mime_type(&path) {
            let Ok(bytes) = std::fs::read(&path) else {
                return Err(format!("Could not read file {name}"));
            };
            // CLI 阶段**不缩放**（`main.ts:222` 的 `autoResizeImages: false`）。
            match pi_core::image_process::process_image(&bytes, mime_type, false, None) {
                pi_core::image_process::ProcessImageResult::Ok {
                    data,
                    mime_type: processed_mime_type,
                    hints,
                } => {
                    collected.images.push((data, processed_mime_type));
                    if hints.is_empty() {
                        collected
                            .text
                            .push_str(&format!("<file name=\"{name}\"></file>\n"));
                    } else {
                        collected.text.push_str(&format!(
                            "<file name=\"{name}\">{}</file>\n",
                            hints.join("\n")
                        ));
                    }
                }
                pi_core::image_process::ProcessImageResult::Err { message } => {
                    collected
                        .text
                        .push_str(&format!("<file name=\"{name}\">{message}</file>\n"));
                }
            }
            continue;
        }

        let Ok(raw) = std::fs::read_to_string(&path) else {
            return Err(format!("Could not read file {name}"));
        };
        let content = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
        collected
            .text
            .push_str(&format!("<file name=\"{name}\">\n{content}\n</file>\n"));
    }
    Ok(collected)
}

/// 组装 user 消息的正文与图片：图片按当前设置归一化，失败/缩放的提示并进正文
/// （ref `agent-session.ts:1716-1723`：`hints` 用 `\n\n` 接在正文后，图片块跟在其后）。
#[must_use]
pub fn build_user_content(
    text: &str,
    images: &[(String, String)],
) -> (String, Vec<(String, String)>) {
    if images.is_empty() {
        return (text.to_string(), Vec::new());
    }
    let auto_resize = pi_core::image_process::auto_resize();
    let mut hints: Vec<String> = Vec::new();
    let mut normalized: Vec<(String, String)> = Vec::with_capacity(images.len());
    for (data, mime_type) in images {
        let Some(bytes) = pi_core::image_process::decode_base64(data) else {
            continue;
        };
        match pi_core::image_process::process_image(
            &bytes,
            mime_type,
            auto_resize,
            Some(pi_core::image_process::resize_options()),
        ) {
            pi_core::image_process::ProcessImageResult::Ok {
                data,
                mime_type,
                hints: image_hints,
            } => {
                normalized.push((data, mime_type));
                hints.extend(image_hints);
            }
            // 失败提示进正文（ref `_normalizePromptImages` 的 `hints.push(processed.message)`）。
            pi_core::image_process::ProcessImageResult::Err { message } => hints.push(message),
        }
    }
    let text = if hints.is_empty() {
        text.to_string()
    } else {
        format!("{text}\n\n{}", hints.join("\n"))
    };
    (text, normalized)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/images")
            .join(name)
    }

    /// 图片：收集成图片块，文本侧只写 `<file>` 空内容（ref `:69-76`）。
    #[test]
    fn image_files_become_attachments() {
        let dir = tempfile::tempdir().expect("临时目录");
        let target = dir.path().join("pic.png");
        std::fs::copy(fixture("pic-1x1.png"), &target).expect("复制夹具");
        let collected = collect_file_args(&["pic.png".to_string()], dir.path()).expect("应成功");
        assert_eq!(collected.images.len(), 1, "应收集到一张图片");
        assert_eq!(collected.images[0].1, "image/png");
        assert_eq!(
            collected.text,
            format!("<file name=\"{}\"></file>\n", target.display())
        );
    }

    /// 文本文件：`<file name="…">\n内容\n</file>\n`，BOM 剥掉。
    #[test]
    fn text_files_are_wrapped_with_newlines() {
        let dir = tempfile::tempdir().expect("临时目录");
        let target = dir.path().join("a.txt");
        std::fs::write(&target, "\u{feff}hello").expect("写文件");
        let collected = collect_file_args(&["a.txt".to_string()], dir.path()).expect("应成功");
        assert!(collected.images.is_empty());
        assert_eq!(
            collected.text,
            format!("<file name=\"{}\">\nhello\n</file>\n", target.display())
        );
    }

    #[test]
    fn empty_files_are_skipped_and_missing_files_fail() {
        let dir = tempfile::tempdir().expect("临时目录");
        std::fs::write(dir.path().join("empty.txt"), "").expect("写空文件");
        let collected = collect_file_args(&["empty.txt".to_string()], dir.path()).expect("应成功");
        assert_eq!(collected, CollectedFiles::default(), "空文件应被跳过");

        let message =
            collect_file_args(&["nope.txt".to_string()], dir.path()).expect_err("不存在应报错");
        assert!(message.starts_with("File not found: "), "{message}");
    }

    /// 坏图片：CLI 阶段（`autoResizeImages: false`）不解码 ⇒ 仍当图片收下，
    /// 失败要到组装 prompt 时才暴露（ref `image-process.ts:109-118` 与
    /// `agent-session.ts:1575-1595`：失败提示进正文、图片被丢弃）。
    #[test]
    fn undecodable_image_fails_later_when_the_prompt_is_built() {
        let dir = tempfile::tempdir().expect("临时目录");
        let target = dir.path().join("bad.png");
        std::fs::write(&target, [0x89, b'P', b'N', b'G', 0x00]).expect("写坏图");
        let collected = collect_file_args(&["bad.png".to_string()], dir.path()).expect("应成功");
        assert_eq!(collected.images.len(), 1, "CLI 阶段不解码，先收下");
        assert_eq!(
            collected.text,
            format!("<file name=\"{}\"></file>\n", target.display())
        );

        // 组装 prompt 时解码失败 ⇒ 图片被丢弃，提示接在正文后。
        let (text, images) = build_user_content("看图", &collected.images);
        assert!(images.is_empty(), "解不开的图片不应进请求");
        assert!(
            text.starts_with("看图\n\n[Image omitted:"),
            "失败提示应接在正文后：{text}"
        );
    }

    /// 组装正文：图片保留，缩放提示以 `\n\n` 接在正文后。
    #[test]
    fn user_content_appends_hints_after_a_blank_line() {
        let (text, images) = build_user_content("看这张图", &[]);
        assert_eq!(text, "看这张图");
        assert!(images.is_empty());

        // 1×1 PNG 不会缩放 ⇒ 无提示、图片保留。
        let png = std::fs::read(fixture("pic-1x1.png")).expect("读夹具");
        let data = pi_core::tools::read::base64_encode(&png);
        let (text, images) = build_user_content("看图", &[(data.clone(), "image/png".to_string())]);
        assert_eq!(text, "看图");
        assert_eq!(images, vec![(data, "image/png".to_string())]);
    }
}
