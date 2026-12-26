//! P7-7c2b：`/settings` 改值写回 `settings.json`（读-改-写，保留未知键）。

use pi_cli::settings;
use pi_cli::settings::{
    json_key_for, json_setting_path, json_value_for, persist_change, persist_nested_setting,
    persist_setting, SettingKind,
};

fn tempdir() -> std::path::PathBuf {
    let base = std::env::temp_dir().join(format!(
        "pi-rs-settings-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).expect("建临时目录");
    base
}

/// 未知键必须原样保留（ref 的读-改-写语义；用户配置里有很多本实现不认识的项）。
#[test]
fn persist_preserves_unknown_keys() {
    let dir = tempdir();
    let path = dir.join("settings.json");
    std::fs::write(
        &path,
        r#"{"theme":"dark","nested":{"a":1},"autoCompact":true}"#,
    )
    .expect("写初始 settings");

    persist_setting(&dir, "autoCompact", serde_json::Value::Bool(false)).expect("落盘成功");

    let text = std::fs::read_to_string(&path).expect("读回");
    let value: serde_json::Value = serde_json::from_str(&text).expect("合法 JSON");
    assert_eq!(
        value["autoCompact"],
        serde_json::Value::Bool(false),
        "目标键应被覆盖"
    );
    assert_eq!(
        value["theme"],
        serde_json::Value::String("dark".into()),
        "未知键不得丢失"
    );
    assert_eq!(
        value["nested"]["a"],
        serde_json::json!(1),
        "嵌套未知键不得丢失"
    );
    assert!(
        !text.ends_with('\n'),
        "官方 settings-manager 写 JSON.stringify 结果，不追加尾换行"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// 文件不存在时创建；顶层不是对象时返回错误（不静默覆盖）。
#[test]
fn persist_creates_file_and_rejects_non_object() {
    let dir = tempdir();
    persist_setting(&dir, "quietStartup", serde_json::Value::Bool(true)).expect("新建成功");
    let text = std::fs::read_to_string(dir.join("settings.json")).expect("读回");
    assert!(
        text.contains("\"quietStartup\": true"),
        "应写入新键：{text}"
    );

    std::fs::write(dir.join("settings.json"), "[1,2]").expect("写数组");
    let err = persist_setting(&dir, "quietStartup", serde_json::Value::Bool(false))
        .expect_err("顶层数组应报错");
    assert!(err.contains("顶层不是 JSON 对象"), "错误应说明原因：{err}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// id → JSON 键 + 值类型的映射：抽查布尔/数字/字符串三类，并确认子菜单条目返回 `None`。
#[test]
fn json_key_and_value_mapping() {
    assert_eq!(
        json_setting_path("autocompact"),
        Some(("compaction", Some("enabled"), SettingKind::Bool))
    );
    assert_eq!(
        json_setting_path("clear-on-shrink"),
        Some(("terminal", Some("clearOnShrink"), SettingKind::Bool))
    );
    assert_eq!(
        json_setting_path("terminal-progress"),
        Some(("terminal", Some("showTerminalProgress"), SettingKind::Bool))
    );
    assert_eq!(
        json_setting_path("cache-warming-mode"),
        Some(("cacheWarming", None, SettingKind::Text))
    );
    assert_eq!(
        json_setting_path("mermaid-rendering"),
        Some(("markdown", Some("mermaid"), SettingKind::Text))
    );
    assert_eq!(
        json_key_for("editor-padding"),
        Some(("editorPaddingX", SettingKind::Number))
    );
    assert_eq!(
        json_key_for("transport"),
        Some(("transport", SettingKind::Text))
    );
    assert_eq!(json_key_for("theme"), None, "主题是子菜单，不走这里");

    assert_eq!(
        json_value_for(SettingKind::Bool, "false"),
        Some(serde_json::Value::Bool(false))
    );
    assert_eq!(
        json_value_for(SettingKind::Bool, "yes"),
        None,
        "非法布尔不得落盘"
    );
    assert_eq!(
        json_value_for(SettingKind::Number, "2"),
        Some(serde_json::json!(2))
    );
    assert_eq!(json_value_for(SettingKind::Number, "two"), None);
    assert_eq!(
        json_value_for(SettingKind::Text, "auto"),
        Some(serde_json::Value::String("auto".into()))
    );
}

/// 生产路径：`persist_change` 把界面的 `("autocompact","false")` 写成 `"autoCompact": false`。
/// 同时验证"标签值不落盘"的分支（`http-idle-timeout` 的 `5 min` ⇒ `Ok(false)`，文件不变）。
#[test]
fn persist_change_writes_expected_json() {
    let dir = tempdir();
    assert_eq!(persist_change(&dir, "autocompact", "false"), Ok(true));
    let value: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("settings.json")).expect("读回"))
            .expect("合法 JSON");
    assert_eq!(
        value["compaction"]["enabled"],
        serde_json::Value::Bool(false),
        "Auto-compact 必须写进 compaction.enabled，不能写顶层 autoCompact"
    );
    assert_eq!(persist_change(&dir, "clear-on-shrink", "true"), Ok(true));
    assert_eq!(persist_change(&dir, "terminal-progress", "true"), Ok(true));
    assert_eq!(persist_change(&dir, "cache-warming-mode", "off"), Ok(true));
    assert_eq!(persist_change(&dir, "mermaid-rendering", "final"), Ok(true));
    let value: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("settings.json")).expect("读回"))
            .expect("合法 JSON");
    assert_eq!(
        value["terminal"]["clearOnShrink"],
        serde_json::Value::Bool(true)
    );
    assert_eq!(
        value["terminal"]["showTerminalProgress"],
        serde_json::Value::Bool(true)
    );
    assert_eq!(value["cacheWarming"], serde_json::json!("off"));
    assert_eq!(value["markdown"]["mermaid"], serde_json::json!("final"));

    assert_eq!(persist_change(&dir, "editor-padding", "2"), Ok(true));
    let value: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("settings.json")).expect("读回"))
            .expect("合法 JSON");
    assert_eq!(value["editorPaddingX"], serde_json::json!(2));

    // 标签值：`5 min` 走标签→毫秒表 ⇒ 写 300000（ref `http-dispatcher.ts:8-14`）
    assert_eq!(persist_change(&dir, "http-idle-timeout", "5 min"), Ok(true));
    let value: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("settings.json")).expect("读回"))
            .expect("合法 JSON");
    assert_eq!(value["httpIdleTimeoutMs"], serde_json::json!(300000));
    assert_eq!(
        persist_change(&dir, "http-idle-timeout", "disabled"),
        Ok(true)
    );
    let value: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("settings.json")).expect("读回"))
            .expect("合法 JSON");
    assert_eq!(
        value["httpIdleTimeoutMs"],
        serde_json::json!(0),
        "disabled 应写 0"
    );

    // `/settings` 的 Show images / Image width：写在 `terminal` 段里
    // （ref `settings-manager.ts:1205-1207` 的 `showImages`、`:1219-1231` 的 `imageWidthCells`）。
    assert_eq!(persist_change(&dir, "show-images", "false"), Ok(true));
    assert_eq!(persist_change(&dir, "image-width-cells", "80"), Ok(true));
    let value: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("settings.json")).expect("读回"))
            .expect("合法 JSON");
    assert_eq!(
        value["terminal"]["showImages"],
        serde_json::Value::Bool(false)
    );
    assert_eq!(value["terminal"]["imageWidthCells"], serde_json::json!(80));
    // 非数字的宽度不落盘（`Math.max(1, Math.floor(w))` 之前就没有可解析的数）。
    assert_eq!(persist_change(&dir, "image-width-cells", "wide"), Ok(false));
    // 未知标签 ⇒ 不写、不报错
    let before = std::fs::read_to_string(dir.join("settings.json")).expect("读回");
    assert_eq!(
        persist_change(&dir, "http-idle-timeout", "9 min"),
        Ok(false)
    );
    let after = std::fs::read_to_string(dir.join("settings.json")).expect("读回");
    assert_eq!(before, after, "无效标签不得改动文件");

    // 子菜单条目：不落盘
    assert_eq!(persist_change(&dir, "theme", "light"), Ok(false));
    let _ = std::fs::remove_dir_all(&dir);
}

/// 嵌套段落盘（`warnings.anthropicExtraUsage`）：段不在时创建、段被保留、段不是对象时报错。
#[test]
fn persist_nested_section() {
    let dir = tempdir();
    std::fs::write(
        dir.join("settings.json"),
        r#"{"theme":"dark","warnings":{"other":1}}"#,
    )
    .expect("写初始 settings");
    persist_nested_setting(
        &dir,
        "warnings",
        "anthropicExtraUsage",
        serde_json::Value::Bool(false),
    )
    .expect("写入成功");
    let value: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("settings.json")).expect("读回"))
            .expect("合法 JSON");
    assert_eq!(
        value["warnings"]["anthropicExtraUsage"],
        serde_json::json!(false)
    );
    assert_eq!(
        value["warnings"]["other"],
        serde_json::json!(1),
        "段内其它键不得丢失"
    );
    assert_eq!(
        value["theme"],
        serde_json::json!("dark"),
        "顶层其它键不得丢失"
    );

    // 段存在但不是对象 ⇒ 报错
    std::fs::write(dir.join("settings.json"), r#"{"warnings":true}"#).expect("写坏段");
    let err = persist_nested_setting(
        &dir,
        "warnings",
        "anthropicExtraUsage",
        serde_json::Value::Bool(true),
    )
    .expect_err("段不是对象应报错");
    assert!(err.contains("不是 JSON 对象"), "错误应说明原因：{err}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// F296：图片两项写在 `images` 段里，而不是顶层（ref `settings-manager.ts:1310-1333`）。
#[test]
fn image_settings_are_written_into_the_images_section() {
    let dir = tempdir();
    assert_eq!(
        persist_change(&dir, "auto-resize-images", "false"),
        Ok(true)
    );
    assert_eq!(persist_change(&dir, "block-images", "true"), Ok(true));
    let value: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("settings.json")).expect("读回"))
            .expect("合法 JSON");
    assert_eq!(
        value["images"]["autoResize"],
        serde_json::Value::Bool(false),
        "autoResize 必须在 images 段里"
    );
    assert_eq!(
        value["images"]["blockImages"],
        serde_json::Value::Bool(true)
    );
    assert!(
        value.get("autoResizeImages").is_none() && value.get("blockImages").is_none(),
        "不应再写上游不读的顶层键：{value}"
    );
}

/// `/settings` 面板的「当前值」必须来自真实配置，而不是条目表里的静态默认值。
///
/// 真机现象（本轮发现）：`settings.json` 里写着 `terminal.imageWidthCells=120`、
/// `terminal.showImages=false`、`autoCompact=false`，打开 `/settings` 仍显示
/// `60` / `true` / `true` ⇒ 用户在面板里看到的是一份"全新默认配置"。
/// ref 的 `SettingsList` 每项都带 `currentValue`（`settings-selector.ts:146-760`），
/// 读的是实时配置。
#[test]
fn current_ui_value_reads_the_live_configuration() {
    use settings::{current_ui_value, HTTP_IDLE_TIMEOUT_CHOICES};

    let root: serde_json::Value = serde_json::from_str(
        r#"{"compaction":{"enabled":false},"editorPaddingX":2,"httpIdleTimeoutMs":300000,
            "terminal":{"showImages":false,"imageWidthCells":120,"clearOnShrink":true,"showTerminalProgress":true},
            "images":{"autoResize":false,"blockImages":true},
            "cacheWarming":"off","markdown":{"mermaid":"final"},
            "hideThinkingBlock":true}"#,
    )
    .expect("合法 JSON");

    assert_eq!(
        current_ui_value(&root, "autocompact"),
        Some("false".to_string())
    );
    assert_eq!(
        current_ui_value(&root, "editor-padding"),
        Some("2".to_string())
    );
    assert_eq!(
        current_ui_value(&root, "show-images"),
        Some("false".to_string())
    );
    assert_eq!(
        current_ui_value(&root, "image-width-cells"),
        Some("120".to_string())
    );
    assert_eq!(
        current_ui_value(&root, "auto-resize-images"),
        Some("false".to_string())
    );
    assert_eq!(
        current_ui_value(&root, "block-images"),
        Some("true".to_string())
    );
    assert_eq!(
        current_ui_value(&root, "hide-thinking"),
        Some("true".to_string())
    );
    assert_eq!(
        current_ui_value(&root, "clear-on-shrink"),
        Some("true".to_string())
    );
    assert_eq!(
        current_ui_value(&root, "terminal-progress"),
        Some("true".to_string())
    );
    assert_eq!(
        current_ui_value(&root, "cache-warming-mode"),
        Some("off".to_string())
    );
    assert_eq!(
        current_ui_value(&root, "mermaid-rendering"),
        Some("final".to_string())
    );
    // 毫秒 → 标签（ref `formatHttpIdleTimeoutMs`）。
    let label = HTTP_IDLE_TIMEOUT_CHOICES
        .iter()
        .find(|(_, ms)| *ms == 300_000)
        .map(|(label, _)| (*label).to_string())
        .expect("5 min 应在标签表里");
    assert_eq!(current_ui_value(&root, "http-idle-timeout"), Some(label));

    // 缺省值口径（ref 的默认：showImages=true / imageWidthCells=60 / autoResize=true）。
    let empty: serde_json::Value = serde_json::from_str("{}").expect("合法 JSON");
    assert_eq!(
        current_ui_value(&empty, "show-images"),
        Some("true".to_string())
    );
    assert_eq!(
        current_ui_value(&empty, "image-width-cells"),
        Some("60".to_string())
    );
    assert_eq!(
        current_ui_value(&empty, "auto-resize-images"),
        Some("true".to_string())
    );
    assert_eq!(
        current_ui_value(&empty, "block-images"),
        Some("false".to_string())
    );
    // 没配过的普通项、复合子菜单：交给静态默认值（返回 None）。
    assert_eq!(current_ui_value(&empty, "editor-padding"), None);
    assert_eq!(current_ui_value(&empty, "warnings"), None);
    assert_eq!(current_ui_value(&empty, "theme"), None);
}

/// `/settings` 面板必须显示真实配置（pty 端到端）：改值落盘 → 重开面板显示新值。
///
/// 这是本轮发现的最直接的回归面：面板的 `current` 曾经只来自静态表，
/// 于是无论 settings.json 写什么，面板都显示默认值。
#[test]
fn settings_panel_shows_persisted_values_end_to_end() {
    let Some(node) = std::process::Command::new("sh")
        .arg("-c")
        .arg("command -v node")
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
        .filter(|text| !text.is_empty())
    else {
        eprintln!("跳过：本机没有 node");
        return;
    };
    let _ = node;
    let tmp = tempdir();
    let agent = tmp.join("agent");
    let sess = tmp.join("sessions");
    let work = tmp.join("work");
    let home = tmp.join("home");
    for dir in [&agent, &sess, &work, &home] {
        std::fs::create_dir_all(dir).expect("建目录");
    }
    std::fs::write(
        agent.join("settings.json"),
        r#"{"autoCompact":false,"terminal":{"showImages":false,"imageWidthCells":120}}"#,
    )
    .expect("写 settings");
    let keys = tmp.join("keys.json");
    std::fs::write(
        &keys,
        r#"[{"waitStable":{"quietMs":1500,"timeoutMs":60000}},
            {"text":"/settings"},{"delayMs":600},{"text":"\r"},{"delayMs":900},{"mark":"open"},
            {"text":"\u001b"},{"delayMs":300},
            {"text":"\u0003"},{"delayMs":300},{"text":"\u0004"},{"delayMs":900}]"#,
    )
    .expect("写 keys");
    let raw = tmp.join("raw.bin");
    let code = tmp.join("code.txt");
    std::fs::create_dir_all(tmp.join("steps")).expect("建 steps");
    let status = std::process::Command::new("python3")
        .arg(
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../tools/difftest/pty-helper.py"),
        )
        .arg("--cols")
        .arg("100")
        .arg("--rows")
        .arg("40")
        .arg("--exit-code-file")
        .arg(&code)
        .arg("--out")
        .arg(&raw)
        .arg("--script")
        .arg(&keys)
        .arg("--marks")
        .arg(tmp.join("steps/marks.jsonl"))
        .arg("--")
        .arg(env!("CARGO_BIN_EXE_pi-rs"))
        .current_dir(&work)
        .env("PI_IMAGE_PROTOCOL", "kitty")
        .env("PI_CODING_AGENT_DIR", &agent)
        .env("PI_CODING_AGENT_SESSION_DIR", &sess)
        .env("HOME", &home)
        .env("COLORTERM", "")
        .env("LANG", "zh_CN.UTF-8")
        .env("LC_ALL", "zh_CN.UTF-8")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .expect("运行 pty-helper");
    assert!(status.success(), "pty-helper 应成功");
    let text = String::from_utf8_lossy(&std::fs::read(&raw).expect("读 raw")).to_string();
    // 去转义后按行看：面板里的三行值必须是配置里的值。
    let plain: String = {
        let mut out = String::new();
        let mut chars = text.chars().peekable();
        while let Some(ch) = chars.next() {
            if ch == '\u{1b}' {
                if chars.peek() == Some(&'[') {
                    let _ = chars.next();
                    for next in chars.by_ref() {
                        if ('@'..='~').contains(&next) {
                            break;
                        }
                    }
                } else if chars.peek() == Some(&']') {
                    let _ = chars.next();
                    for next in chars.by_ref() {
                        if next == '\u{7}' {
                            break;
                        }
                    }
                }
                continue;
            }
            plain_push(&mut out, ch);
        }
        out
    };
    assert!(
        plain.contains("Auto-compact") && plain.contains("false"),
        "面板应显示 `Auto-compact false`（配置里是 false）。屏幕：\n{plain}"
    );
    assert!(
        plain.contains("Show images") && plain.contains("false"),
        "面板应显示 `Show images false`（配置里是 false）。屏幕：\n{plain}"
    );
    assert!(
        plain.contains("Image width") && plain.contains("120"),
        "面板应显示 `Image width 120`（配置里是 120）。屏幕：\n{plain}"
    );
}

fn plain_push(out: &mut String, ch: char) {
    if ch == '\r' || ch == '\n' {
        out.push('\n');
    } else {
        out.push(ch);
    }
}
