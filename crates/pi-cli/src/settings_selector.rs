//! `/settings` 选择器的**纯逻辑**部分（P7-7c1）。
//!
//! 规格来源：
//! - 条目顺序 = ref `settings-selector.ts:464-724` 的基础数组 + `:730-836` 的 9 次
//!   `items.splice(<固定下标>, 0, ...)`。`capabilities.images=false` 时 `show-images`/
//!   `image-width-cells` 不入列（`:728`），于是基础 22 条 + 插入 9 条 = **31 条**，与 golden 的
//!   `(1/31)` 一致；插入下标从 `1` 开始（`:747`）⇒ 前 10 行是"autocompact + 插入的 9 条"，
//!   这正是 golden 里的顺序（Auto-compact, Auto-resize images, Block images, … Terminal progress）。
//! - 渲染 = pi-tui `components/settings-list.ts:131-175`：
//!   `maxLabelWidth = min(36, 全部条目最大 label 宽)`；行 = `prefix + label 补空格 + "  " + 当前值`；
//!   需要滚动时追加 `  (i/n)`；随后空行 + `description` 按 `width-4` 折行（每行前两空格）；
//!   最后是提示行 `  Type to search · Enter/Space to change · Esc to cancel`。
//!
//! 本模块只做"状态 → 行"的纯函数，按键与 I/O 留在 `tui.rs`。

/// 当前终端是否支持内联图片（`settings-selector.ts:727-744` 的 `supportsImages`）。
///
/// 走 pi-tui 的能力探测（`$TERM`/`$TERM_PROGRAM` 与 `terminal.images` 覆盖）。
fn images_supported() -> bool {
    pi_tui::image::images_protocol().is_some()
}

/// 一个设置条目。
#[derive(Debug, Clone, Copy)]
pub struct SettingsItem {
    /// 稳定 id（回调 switch 用），`switch (id)` 见 `settings-selector.ts:842-953`。
    pub id: &'static str,
    /// 行内 label。
    pub label: &'static str,
    /// 选中时展示的描述。
    pub description: &'static str,
    /// 当前值（字符串形态；ref 的 `currentValue`）。
    pub current: &'static str,
    /// 可选值（空 slice = 走自定义子菜单，ref 的 `warnings`/`model-thinking`/`theme` 等）。
    pub values: &'static [&'static str],
}

/// 条目表（顺序见模块文档；`capabilities.images=false` 口径）。
pub const SETTINGS_ITEMS: &[SettingsItem] = &[
    SettingsItem {
        id: "autocompact",
        label: "Auto-compact",
        description: "Automatically compact context when it gets too large",
        current: "true",
        values: &["true", "false"],
    },
    SettingsItem {
        id: "show-images",
        label: "Show images",
        description: "Render images inline in terminal",
        current: "true",
        values: &["true", "false"],
    },
    SettingsItem {
        id: "image-width-cells",
        label: "Image width",
        description: "Preferred inline image width in terminal cells",
        current: "60",
        values: &["60", "80", "120"],
    },
    SettingsItem {
        id: "auto-resize-images",
        label: "Auto-resize images",
        description: "Resize large images to 2000x2000 max for better model compatibility",
        current: "true",
        values: &["true", "false"],
    },
    SettingsItem {
        id: "block-images",
        label: "Block images",
        description: "Prevent images from being sent to LLM providers",
        current: "false",
        values: &["true", "false"],
    },
    SettingsItem {
        id: "skill-commands",
        label: "Skill commands",
        description: "Register skills as /skill:name commands",
        current: "true",
        values: &["true", "false"],
    },
    SettingsItem {
        id: "show-hardware-cursor",
        label: "Show hardware cursor",
        description: "Show the terminal cursor while still positioning it for IME support",
        current: "false",
        values: &["true", "false"],
    },
    SettingsItem {
        id: "editor-padding",
        label: "Editor padding",
        description: "Horizontal padding for input editor (0-3)",
        current: "0",
        values: &["0", "1", "2", "3"],
    },
    SettingsItem {
        id: "output-padding",
        label: "Output padding",
        description: "Horizontal padding for user messages, assistant messages, and thinking",
        current: "1",
        values: &["0", "1"],
    },
    SettingsItem {
        id: "autocomplete-max-visible",
        label: "Autocomplete max items",
        description: "Max visible items in autocomplete dropdown (3-20)",
        current: "5",
        values: &["3", "5", "7", "10", "15", "20"],
    },
    SettingsItem {
        id: "clear-on-shrink",
        label: "Clear on shrink",
        description: "Clear empty rows when content shrinks (may cause flicker)",
        current: "false",
        values: &["true", "false"],
    },
    SettingsItem {
        id: "terminal-progress",
        label: "Terminal progress",
        description: "Show OSC 9;4 progress indicators in the terminal tab bar",
        current: "false",
        values: &["true", "false"],
    },
    SettingsItem {
        id: "steering-mode",
        label: "Steering mode",
        description: "Enter while streaming queues steering messages. 'one-at-a-time': deliver one, wait for response. 'all': deliver all at once.",
        current: "one-at-a-time",
        values: &["one-at-a-time", "all"],
    },
    SettingsItem {
        id: "follow-up-mode",
        label: "Follow-up mode",
        description: "Esc queues follow-up messages until agent stops. 'one-at-a-time': deliver one, wait for response. 'all': deliver all at once.",
        current: "one-at-a-time",
        values: &["one-at-a-time", "all"],
    },
    SettingsItem {
        id: "transport",
        label: "Transport",
        description: "Preferred transport for providers that support multiple transports",
        current: "auto",
        values: &["sse", "websocket", "websocket-cached", "auto"],
    },
    SettingsItem {
        id: "http-idle-timeout",
        label: "HTTP idle timeout",
        description: "Maximum idle gap while waiting for HTTP headers or body chunks. Disable for local models that pause longer than five minutes.",
        current: "5 min",
        values: &["30 sec", "1 min", "2 min", "5 min", "disabled"],
    },
    SettingsItem {
        id: "cache-warming-mode",
        label: "Cache warming",
        description: "off; streaming while the agent runs; idle also between runs while continuation stays profitable",
        current: "streaming",
        values: &["off", "streaming", "idle"],
    },
    SettingsItem {
        id: "hide-thinking",
        label: "Hide thinking",
        description: "Hide thinking blocks in assistant responses",
        current: "false",
        values: &["true", "false"],
    },
    SettingsItem {
        id: "mermaid-rendering",
        label: "Mermaid diagrams",
        description: "Render Mermaid code blocks as Unicode diagrams",
        current: "streaming",
        values: &["off", "final", "streaming"],
    },
    SettingsItem {
        id: "cache-miss-notices",
        label: "Cache miss notices",
        description: "Show transcript notices for cache costs and provider recovery diagnostics",
        current: "false",
        values: &["true", "false"],
    },
    SettingsItem {
        id: "collapse-changelog",
        label: "Collapse changelog",
        description: "Show condensed changelog after updates",
        current: "false",
        values: &["true", "false"],
    },
    SettingsItem {
        id: "quiet-startup",
        label: "Quiet startup",
        description: "Disable verbose printing at startup",
        current: "false",
        values: &["true", "false"],
    },
    SettingsItem {
        id: "install-telemetry",
        label: "Install telemetry",
        description: "Send an anonymous version/update ping after changelog-detected updates",
        current: "true",
        values: &["true", "false"],
    },
    SettingsItem {
        id: "default-project-trust",
        label: "Default project trust",
        description: "Fallback behavior when no extension or saved trust decision decides project trust",
        current: "Ask",
        values: &[],
    },
    SettingsItem {
        id: "double-escape-action",
        label: "Double-escape action",
        description: "Action when pressing Escape twice with empty editor",
        current: "tree",
        values: &["tree", "fork", "none"],
    },
    SettingsItem {
        id: "tree-filter-mode",
        label: "Tree filter mode",
        description: "Default filter when opening /tree",
        current: "default",
        values: &["default", "no-tools", "user-only", "labeled-only", "all"],
    },
    SettingsItem {
        id: "warnings",
        label: "Warnings",
        description: "Enable or disable individual warnings",
        current: "configure",
        values: &[],
    },
    SettingsItem {
        id: "model-thinking",
        label: "Default thinking level per model",
        description: "Override the default thinking level for specific models. ${cycleThinkingKey} cycles in-session.",
        current: "none",
        values: &[],
    },
    SettingsItem {
        id: "tui-mode",
        label: "TUI mode",
        description: "Interface layout; fullscreen mode is experimental",
        current: "regular",
        values: &["regular", "fullscreen"],
    },
    SettingsItem {
        id: "fullscreen-exit-output",
        label: "Fullscreen exit output",
        description: "Print the transcript or only a session resume hint when exiting fullscreen mode",
        current: "transcript",
        values: &["transcript", "resume-hint"],
    },
    SettingsItem {
        id: "fullscreen-scrollbar",
        label: "Fullscreen scrollbar",
        description: "Scrollbar behavior in fullscreen mode; has no effect in regular mode",
        current: "auto",
        values: &["auto", "always", "hidden"],
    },
    SettingsItem {
        id: "fullscreen-copy-on-select",
        label: "Fullscreen copy on select",
        description: "Automatically copy selected text in fullscreen mode; disable to copy selections with Ctrl+X",
        current: "true",
        values: &["true", "false"],
    },
    SettingsItem {
        id: "theme",
        label: "Theme",
        description: "Color theme for the interface",
        current: "dark",
        values: &[],
    },
];

/// 选择器状态：搜索框内容 + 选中下标。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsSelector {
    /// 搜索框内容（`enableSearch: true`，ref `:955`）。
    pub query: String,
    /// 选中下标（**过滤后**列表里的下标）。
    pub selected: usize,
    /// 用户改过的值（条目下标 → 新值）；未改过的用 `SETTINGS_ITEMS[i].current`。
    pub overrides: std::collections::BTreeMap<usize, String>,
    /// 刚被 Enter 打开的子菜单条目 id（`None` = 没有）。由调用点消费。
    pub pending_submenu: Option<&'static str>,
    /// Theme 的当前值（子菜单需要；settings.json 的 `theme` 默认 `dark`）。
    pub current_of_theme: String,
    /// 当前模型 id（`per-model thinking` 子菜单要列出它；由调用点填入）。
    pub last_model_id: Option<String>,
    /// 当前 provider（同上）。
    pub last_provider_id: Option<String>,
    /// 终端是否支持内联图片：决定 `Show images` / `Image width` 是否入列
    /// （ref `settings-selector.ts:727-744` 的 `supportsImages`）。
    pub images_supported: bool,
}

impl SettingsSelector {
    /// 新建选择器（默认选中第 0 条）。
    #[must_use]
    pub fn new() -> Self {
        Self::with_images(images_supported())
    }

    /// 显式指定"终端是否支持图片"（测试用；生产走 [`SettingsSelector::new`] 的能力探测）。
    #[must_use]
    pub fn with_images(images_supported: bool) -> Self {
        Self {
            images_supported,
            query: String::new(),
            selected: 0,
            overrides: std::collections::BTreeMap::new(),
            pending_submenu: None,
            current_of_theme: "dark".to_string(),
            last_model_id: None,
            last_provider_id: None,
        }
    }

    /// 用**真实配置**填「当前值」（ref `SettingsList` 每项的 `currentValue`）。
    ///
    /// `values` 里的 id 必须在 [`SETTINGS_ITEMS`] 里；找不到的值忽略（未知 id 不报错，
    /// 保持静态默认值）。同一个 id 多次出现时以最后一次为准。
    pub fn seed_current<'a, I: IntoIterator<Item = (&'a str, String)>>(&mut self, values: I) {
        let index_of = |id: &str| SETTINGS_ITEMS.iter().position(|item| item.id == id);
        for (id, value) in values {
            if let Some(index) = index_of(id) {
                self.overrides.insert(index, value);
            }
        }
    }

    /// 过滤后的条目下标（大小写无关子串匹配 id/label/description）。
    ///
    /// 终端不支持图片协议时，`Show images` / `Image width` 两项**不出现**
    /// （ref `settings-selector.ts:727-744`：`if (supportsImages)` 才 splice 进列表）。
    #[must_use]
    pub fn filtered_indices(&self) -> Vec<usize> {
        let query = self.query.trim().to_lowercase();
        let image_ok = self.images_supported;
        let visible = |item: &SettingsItem| {
            image_ok || !matches!(item.id, "show-images" | "image-width-cells")
        };
        if query.is_empty() {
            return (0..SETTINGS_ITEMS.len())
                .filter(|index| SETTINGS_ITEMS.get(*index).is_some_and(visible))
                .collect();
        }
        SETTINGS_ITEMS
            .iter()
            .enumerate()
            .filter(|(_, item)| visible(item))
            .filter(|(_, item)| {
                item.id.to_lowercase().contains(&query)
                    || item.label.to_lowercase().contains(&query)
                    || item.description.to_lowercase().contains(&query)
            })
            .map(|(i, _)| i)
            .collect()
    }

    /// 追加一个字符到搜索框（过滤后选中下标归零，对齐"搜索即重置"）。
    pub fn push(&mut self, ch: char) {
        self.query.push(ch);
        self.selected = 0;
    }

    /// 条目当前值（用户改过就取改后的）。下标越界时返回 `""`（**不 panic**）。
    ///
    /// fuzz 用例 `p78a_selector_fuzz` 曾经用越界下标触发
    /// `index out of bounds: the len is 31 but the index is 38`。
    #[must_use]
    pub fn current_of(&self, index: usize) -> &str {
        if let Some(value) = self.overrides.get(&index) {
            return value.as_str();
        }
        SETTINGS_ITEMS.get(index).map_or("", |item| item.current)
    }

    /// 上移选中项（ref `settings-list.ts:233-235`：**到头环绕到末行**）。
    pub fn move_up(&mut self) {
        let len = self.filtered_indices().len();
        if len == 0 {
            return;
        }
        self.selected = if self.selected == 0 {
            len - 1
        } else {
            self.selected - 1
        };
    }

    /// 下移选中项（ref `settings-list.ts:236-238`：**到尾环绕到首行**）。
    pub fn move_down(&mut self) {
        let len = self.filtered_indices().len();
        if len == 0 {
            return;
        }
        self.selected = if self.selected == len - 1 {
            0
        } else {
            self.selected + 1
        };
    }

    /// 激活当前条目（ref `settings-list.ts:264-292` 的 `activateItem`）。
    ///
    /// - 有 `values` ⇒ 循环到**下一个**值并回调（这里只改内部状态，写盘见 c2 的后续切片）；
    /// - 无 `values` ⇒ ref 打开子菜单（`warnings`/`model-thinking`/`theme`），本切片不实现 ⇒ 无动作。
    pub fn activate(&mut self) -> Option<(&'static str, String)> {
        let indices = self.filtered_indices();
        let index = *indices.get(self.selected)?;
        let item = &SETTINGS_ITEMS[index];
        if item.values.is_empty() {
            // 子菜单条目（ref `settings-list.ts:268-277`）：交给调用点打开对应子菜单。
            match item.id {
                "theme" => self.pending_submenu = Some("theme"),
                "warnings" => self.pending_submenu = Some("warnings"),
                "model-thinking" => self.pending_submenu = Some("model-thinking"),
                other => {
                    let _ = other;
                }
            }
            return None;
        }
        self.pending_submenu = None;
        let current = self.current_of(index).to_string();
        let pos = item.values.iter().position(|v| *v == current).unwrap_or(0);
        let next = item.values[(pos + 1) % item.values.len()].to_string();
        self.overrides.insert(index, next.clone());
        Some((item.id, next))
    }

    /// 删除搜索框最后一个字符。
    pub fn pop(&mut self) {
        self.query.pop();
        self.selected = 0;
    }

    /// 面板行（**不含**上下边框）。
    #[must_use]
    pub fn lines(&self, width: usize) -> Vec<String> {
        const MAX_VISIBLE: usize = 10;
        let indices = self.filtered_indices();
        let max_label_width = SETTINGS_ITEMS
            .iter()
            .map(|item| pi_tui::display_width(item.label))
            .max()
            .unwrap_or(0)
            .min(36);
        let total = indices.len();
        let selected = self.selected.min(total.saturating_sub(1));
        // 可见窗口：ref `getVisibleRange` 让选中项居中并夹在两端。
        let start = selected
            .saturating_sub(MAX_VISIBLE / 2)
            .min(total.saturating_sub(MAX_VISIBLE));
        let end = (start + MAX_VISIBLE).min(total);
        // ref 的 `SettingsList` 自带搜索输入行（`enableSearch: true`，`settings-selector.ts:955`），
        // 渲染在列表之前：golden 的 `>` 行 + 一个空行（T17/T29 行 8/9）。
        let mut lines = vec![
            if self.query.is_empty() {
                ">".to_string()
            } else {
                format!("> {}", self.query)
            },
            String::new(),
        ];
        for pos in start..end {
            let item = &SETTINGS_ITEMS[indices[pos]];
            let prefix = if pos == selected { "→ " } else { "  " };
            let pad = max_label_width.saturating_sub(pi_tui::display_width(item.label));
            let current = self.current_of(indices[pos]);
            lines.push(format!(
                "{prefix}{}{}{}",
                item.label,
                " ".repeat(pad),
                format_args!("  {current}")
            ));
        }
        if start > 0 || end < total {
            lines.push(format!("  ({}/{total})", selected + 1));
        }
        if let Some(&index) = indices.get(selected) {
            let item = &SETTINGS_ITEMS[index];
            if !item.description.is_empty() {
                lines.push(String::new());
                for wrapped in pi_tui::wrap_to_width(item.description, width.saturating_sub(4)) {
                    lines.push(format!("  {wrapped}"));
                }
            }
        }
        lines.push(String::new());
        lines.push("  Type to search · Enter/Space to change · Esc to cancel".to_string());
        lines
    }
}

impl Default for SettingsSelector {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::{SettingsSelector, SETTINGS_ITEMS};

    /// `All` 作用域是**后台渐进扫描**（F232），测试里等它扫完再断言。
    ///
    /// 上层调用方（TUI 主循环）每帧调一次 `poll_all_scan`；这里循环到 `all_loaded` 为止，
    /// 上限防止扫描线程异常时死等。
    pub(super) fn drain_all_scan(selector: &mut super::ResumeSelector) {
        for _ in 0..2000 {
            selector.poll_all_scan();
            if !selector.all_loading {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        panic!("后台扫描未在预期时间内完成");
    }

    /// T17/T29 口径：首屏 10 行 + `(1/31)` + 描述 + 提示，逐字节对齐 golden。
    #[test]
    fn lines_match_t29_panel() {
        let expected = [
            ">",
            "",
            "→ Auto-compact                      true",
            "  Auto-resize images                true",
            "  Block images                      false",
            "  Skill commands                    true",
            "  Show hardware cursor              false",
            "  Editor padding                    0",
            "  Output padding                    1",
            "  Autocomplete max items            5",
            "  Clear on shrink                   false",
            "  Terminal progress                 false",
            "  (1/31)",
            "",
            "  Automatically compact context when it gets too large",
            "",
            "  Type to search · Enter/Space to change · Esc to cancel",
        ];
        assert_eq!(SettingsSelector::with_images(false).lines(100), expected);
    }

    /// 条目表口径：`images=false` 时可见 31 条、`images=true` 时 33 条
    /// （ref `settings-selector.ts:727-744`：支持图片才 splice `Show images` / `Image width`）。
    #[test]
    fn item_table_order_and_size() {
        assert_eq!(SETTINGS_ITEMS.len(), 33, "常量表是「支持图片」的完整口径");
        assert_eq!(
            SettingsSelector::with_images(false)
                .filtered_indices()
                .len(),
            31,
            "capabilities.images=false 口径应为 31 条"
        );
        assert_eq!(
            SettingsSelector::with_images(true).filtered_indices().len(),
            33,
            "capabilities.images=true 口径应为 33 条"
        );
        // 支持图片时，前 4 条是 ref 的 splice 顺序：autocompact → Show images → Image width →
        // Auto-resize images（`settings-selector.ts:730-744`）。
        let with_images = SettingsSelector::with_images(true);
        let labels: Vec<&str> = with_images
            .filtered_indices()
            .into_iter()
            .take(4)
            .filter_map(|index| SETTINGS_ITEMS.get(index).map(|item| item.label))
            .collect();
        assert_eq!(
            labels,
            vec![
                "Auto-compact",
                "Show images",
                "Image width",
                "Auto-resize images"
            ]
        );
        let labels: Vec<&str> = SettingsSelector::with_images(false)
            .filtered_indices()
            .into_iter()
            .take(10)
            .filter_map(|index| SETTINGS_ITEMS.get(index).map(|item| item.label))
            .collect();
        assert_eq!(
            labels,
            vec![
                "Auto-compact",
                "Auto-resize images",
                "Block images",
                "Skill commands",
                "Show hardware cursor",
                "Editor padding",
                "Output padding",
                "Autocomplete max items",
                "Clear on shrink",
                "Terminal progress",
            ]
        );
    }

    /// 31 条当前值：全部来自 **TS 实测**（T29 首屏 10 行 + T30 三屏滚动的其余 21 行）。
    #[test]
    fn current_values_match_ts_recordings() {
        let expected = [
            ("autocompact", "true"),
            ("auto-resize-images", "true"),
            ("block-images", "false"),
            ("skill-commands", "true"),
            ("show-hardware-cursor", "false"),
            ("editor-padding", "0"),
            ("output-padding", "1"),
            ("autocomplete-max-visible", "5"),
            ("clear-on-shrink", "false"),
            ("terminal-progress", "false"),
            ("steering-mode", "one-at-a-time"),
            ("follow-up-mode", "one-at-a-time"),
            ("transport", "auto"),
            ("http-idle-timeout", "5 min"),
            ("cache-warming-mode", "streaming"),
            ("hide-thinking", "false"),
            ("mermaid-rendering", "streaming"),
            ("cache-miss-notices", "false"),
            ("collapse-changelog", "false"),
            ("quiet-startup", "false"),
            ("install-telemetry", "true"),
            ("default-project-trust", "Ask"),
            ("double-escape-action", "tree"),
            ("tree-filter-mode", "default"),
            ("warnings", "configure"),
            ("model-thinking", "none"),
            ("tui-mode", "regular"),
            ("fullscreen-exit-output", "transcript"),
            ("fullscreen-scrollbar", "auto"),
            ("fullscreen-copy-on-select", "true"),
            ("theme", "dark"),
        ];
        // 只比"无图片能力"口径（= TS 录制时的终端）：支持图片时还会多两条。
        let actual: Vec<(&str, &str)> = SettingsSelector::with_images(false)
            .filtered_indices()
            .into_iter()
            .filter_map(|index| SETTINGS_ITEMS.get(index))
            .map(|item| (item.id, item.current))
            .collect();
        assert_eq!(actual, expected);
        // 支持图片时多出的两条：ref 的默认值 `showImages=true` / `imageWidthCells=60`
        // （`settings-manager.ts:1205-1207`、`:1219-1231`）。
        let extra: Vec<(&str, &str)> = SettingsSelector::with_images(true)
            .filtered_indices()
            .into_iter()
            .filter_map(|index| SETTINGS_ITEMS.get(index))
            .filter(|item| matches!(item.id, "show-images" | "image-width-cells"))
            .map(|item| (item.id, item.current))
            .collect();
        assert_eq!(
            extra,
            vec![("show-images", "true"), ("image-width-cells", "60")]
        );
    }

    /// 导航：ref `settings-list.ts:233-238` 是**环绕**（首行上移⇒末行、末行下移⇒首行）。
    #[test]
    fn navigation_wraps_at_ends() {
        // 固定"无图片能力"口径（TS 录制环境）：环绕目标是 31 条里的最后一条。
        let mut selector = SettingsSelector::with_images(false);
        selector.move_up();
        assert_eq!(
            selector.selected,
            selector.filtered_indices().len() - 1,
            "首行上移应环绕到末行"
        );
        let lines = selector.lines(100);
        assert!(lines.iter().any(|l| l == "  (31/31)"), "{lines:?}");
        assert!(lines.iter().any(|l| l.starts_with("→ Theme")), "{lines:?}");
        selector.move_down();
        assert_eq!(selector.selected, 0, "末行下移应环绕到首行");
    }

    /// 激活（Enter/Space）：ref `:278-288` 循环到下一个值；无 values 的条目（子菜单）不动。
    #[test]
    fn activate_cycles_values() {
        let mut selector = SettingsSelector::new();
        assert_eq!(selector.current_of(0), "true");
        assert_eq!(
            selector.activate(),
            Some(("autocompact", "false".to_string()))
        );
        assert_eq!(selector.current_of(0), "false");
        selector.activate();
        assert_eq!(selector.current_of(0), "true");
        let editor = SETTINGS_ITEMS
            .iter()
            .position(|i| i.id == "editor-padding")
            .expect("editor-padding");
        selector.selected = selector
            .filtered_indices()
            .iter()
            .position(|i| *i == editor)
            .expect("idx");
        selector.activate();
        assert_eq!(selector.current_of(editor), "1");
        selector.activate();
        assert_eq!(selector.current_of(editor), "2");
        let theme = SETTINGS_ITEMS
            .iter()
            .position(|i| i.id == "theme")
            .expect("theme");
        selector.selected = selector
            .filtered_indices()
            .iter()
            .position(|i| *i == theme)
            .expect("idx");
        selector.activate();
        assert_eq!(
            selector.current_of(theme),
            "dark",
            "子菜单条目不应被循环改值"
        );
    }

    /// 过滤：查询 `image` 只剩两条 image 相关且选中项归零；无匹配时没有行、也没有描述。
    #[test]
    fn filter_narrows_list() {
        let mut selector = SettingsSelector::new();
        for ch in "image".chars() {
            selector.push(ch);
        }
        let lines = selector.lines(100);
        assert!(
            lines.iter().any(|l| l.contains("Auto-resize images")),
            "{lines:?}"
        );
        assert!(
            lines.iter().any(|l| l.contains("Block images")),
            "{lines:?}"
        );
        assert!(
            !lines.iter().any(|l| l.contains("Auto-compact")),
            "{lines:?}"
        );
        let mut none = SettingsSelector::new();
        for ch in "zzzz".chars() {
            none.push(ch);
        }
        let empty = none.lines(100);
        assert!(
            !empty.iter().any(|l| l.contains("Auto-compact")),
            "{empty:?}"
        );
        assert!(
            empty.iter().all(|l| !l.contains("  (")),
            "空结果不应有滚动标记：{empty:?}"
        );
    }
}

/// `/settings` → Theme 子菜单（ref `settings-selector.ts:236-430` 的 `ThemeSubmenu` +
/// `components/settings-submenu.ts:31-100` 的 `SelectSubmenu`）。
///
/// 三种形态（ref 的 `mode`）：
/// - `Single`：主题列表 + 末项 `Automatic`（切到自动模式）；
/// - `Automatic`：`Light theme` / `Dark theme` / `Apply`（保存并返回）/ `Change mode`（切回单模）；
/// - `PickLight` / `PickDark`：为自动模式挑亮/暗两套主题（选中后回到 `Automatic` 菜单）。
///
/// 落盘形态照 ref `settings-manager.ts:782-797`：单模写主题名，自动模式写
/// `"<light>/<dark>"`（启动时按终端背景在两者间选一，`theme.ts:60-66`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemeMode {
    /// 单一主题。
    Single,
    /// 自动（亮/暗各一套）。
    Automatic,
    /// 正在为自动模式挑"亮"主题。
    PickLight,
    /// 正在为自动模式挑"暗"主题。
    PickDark,
}

/// Theme 子菜单里一次 Enter 的结果（由 `tui.rs` 消费）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThemeAction {
    /// 只改内部状态（切模式、改亮/暗），不落盘。
    None,
    /// 写盘并应用（单模主题名，或 `"<light>/<dark>"`）。
    Persist(String),
    /// 关闭子菜单、回到 `/settings` 主列表。
    Close,
}

/// `/settings` 的 Theme 子菜单状态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThemeSubmenu {
    /// 可选主题名（不含 `Automatic` / `Light theme` 这些功能行）。
    pub themes: Vec<String>,
    /// 单模下的当前主题（决定 `✓`）。
    pub current: String,
    /// 单模列表里选中下标（第 0 项是 `Automatic`）。
    pub selected: usize,
    /// 当前形态。
    pub mode: ThemeMode,
    /// 自动模式的"亮"主题。
    pub light: String,
    /// 自动模式的"暗"主题。
    pub dark: String,
    /// 自动模式菜单里选中下标（0 = Light theme，1 = Dark theme，2 = Apply，3 = Change mode）。
    pub auto_selected: usize,
    /// 挑主题（PickLight/PickDark）时的选中下标。
    pub picker_selected: usize,
    /// 原始设置串（`"dark"` 或 `"light/dark"`；`Apply` 据此决定是否真的有变化）。
    pub setting: String,
    /// `Apply` 之后置真：表示"保存并返回"（ref `:362-368` 的 `Apply` = `Save and go back`）。
    pub done: bool,
}

/// 把 `"light/dark"` 拆成两半（ref `settings-selector.ts:238-250` 的 `parseAutoThemeSetting`）。
#[must_use]
pub fn parse_auto_theme_setting(setting: &str) -> Option<(String, String)> {
    let (light, dark) = setting.split_once('/')?;
    (!light.is_empty() && !dark.is_empty()).then(|| (light.to_string(), dark.to_string()))
}

impl ThemeSubmenu {
    /// 新建；`setting` 是 settings.json 的 `theme` 原文（可能是 `"light/dark"`）。
    ///
    /// 单模时选中项落在当前主题；自动模式时直接从 `Automatic` 菜单开始（ref 构造函数同款）。
    #[must_use]
    pub fn new(themes: Vec<String>, setting: String) -> Self {
        let auto = parse_auto_theme_setting(&setting);
        // 亮/暗缺省：ref `defaultAutomaticThemes`（有 `light`/`dark` 就用，否则取第一个）。
        let pick = |name: &str| {
            themes
                .iter()
                .find(|theme| *theme == name)
                .cloned()
                .or_else(|| themes.first().cloned())
                .unwrap_or_else(|| name.to_string())
        };
        let (light, dark) = match &auto {
            Some((light, dark)) => (light.clone(), dark.clone()),
            None => (pick("light"), pick("dark")),
        };
        let current = match &auto {
            Some((_, dark)) => dark.clone(),
            None => setting.clone(),
        };
        let selected = themes
            .iter()
            .position(|theme| *theme == current)
            .map_or(0, |index| index + 1);
        let mode = if auto.is_some() {
            ThemeMode::Automatic
        } else {
            ThemeMode::Single
        };
        Self {
            themes,
            current,
            selected,
            mode,
            light,
            dark,
            auto_selected: 0,
            picker_selected: 0,
            setting,
            done: false,
        }
    }

    /// 当前形态下的行：(当前标记, 标签, 描述)。
    ///
    /// 标记与标签分开保存：SelectList 把标记画在 label 之前，主列宽度按**标签**算
    /// （T33 golden：`    Automatic  Use …` —— 标签 9 列 + 2 空格分隔）。
    fn rows(&self) -> Vec<(bool, String, Option<String>)> {
        match self.mode {
            ThemeMode::Single => {
                let mut rows = vec![(
                    false,
                    "Automatic".to_string(),
                    Some("Use separate themes for light and dark terminal appearance".to_string()),
                )];
                for theme in &self.themes {
                    rows.push((*theme == self.current, theme.clone(), None));
                }
                rows
            }
            ThemeMode::Automatic => vec![
                (
                    false,
                    "Light theme".to_string(),
                    Some("Theme to use in automatic mode when the terminal is light".to_string()),
                ),
                (
                    false,
                    "Dark theme".to_string(),
                    Some("Theme to use in automatic mode when the terminal is dark".to_string()),
                ),
                (
                    false,
                    "Apply".to_string(),
                    Some("Save and go back".to_string()),
                ),
                (
                    false,
                    "Change mode".to_string(),
                    Some("Switch to one theme for light and dark".to_string()),
                ),
            ],
            ThemeMode::PickLight | ThemeMode::PickDark => self
                .themes
                .iter()
                .map(|theme| {
                    let picked = if self.mode == ThemeMode::PickLight {
                        &self.light
                    } else {
                        &self.dark
                    };
                    (theme == picked, theme.clone(), None)
                })
                .collect(),
        }
    }

    /// 子菜单标题与描述（ref `settings-selector.ts:321-323` / `createThemeSelect`）。
    fn heading(&self) -> (&'static str, &'static str) {
        match self.mode {
            ThemeMode::Single => (
                "Theme",
                "Select a theme, or choose Automatic to follow terminal appearance.",
            ),
            ThemeMode::Automatic => (
                "Automatic Theme",
                "Choose themes for terminal light and dark appearance.",
            ),
            ThemeMode::PickLight => (
                "Light Theme",
                "Select the theme to use for light terminal appearance",
            ),
            ThemeMode::PickDark => (
                "Dark Theme",
                "Select the theme to use for dark terminal appearance",
            ),
        }
    }

    /// 自动模式下"亮/暗"两行的当前值（`automatic_menu_values`）。
    #[must_use]
    pub fn automatic_values(&self) -> (String, String) {
        (self.light.clone(), self.dark.clone())
    }

    /// 当前形态的选中下标。
    #[must_use]
    pub fn cursor(&self) -> usize {
        match self.mode {
            ThemeMode::Single => self.selected,
            ThemeMode::Automatic => self.auto_selected,
            ThemeMode::PickLight | ThemeMode::PickDark => self.picker_selected,
        }
    }

    fn set_cursor(&mut self, value: usize) {
        match self.mode {
            ThemeMode::Single => self.selected = value,
            ThemeMode::Automatic => self.auto_selected = value,
            ThemeMode::PickLight | ThemeMode::PickDark => self.picker_selected = value,
        }
    }

    /// 自动模式下"亮/暗"两行右侧的值（`Light theme  dark` 形态）。
    fn row_value(&self, index: usize) -> Option<&str> {
        match (self.mode, index) {
            (ThemeMode::Automatic, 0) => Some(self.light.as_str()),
            (ThemeMode::Automatic, 1) => Some(self.dark.as_str()),
            _other => None,
        }
    }

    /// 单模下选中 `Automatic` 那一行时的返回值（保留给"是否要切模式"的判断）。
    #[must_use]
    pub fn picked(&self) -> Option<String> {
        if self.mode != ThemeMode::Single || self.selected == 0 {
            None
        } else {
            self.themes.get(self.selected - 1).cloned()
        }
    }

    /// 光标所在行**预览**出来的主题设置串（ref 的 `onThemePreview`：
    /// `settings-selector.ts:298-303/346-348` —— 移动光标就切换预览，不等确认）。
    ///
    /// 返回 `None` = 这一行没有可预览的主题（如单模里的 `Automatic` 功能行）。
    #[must_use]
    pub fn preview(&self) -> Option<String> {
        match self.mode {
            ThemeMode::Single => {
                if self.selected == 0 {
                    None
                } else {
                    self.themes.get(self.selected - 1).cloned()
                }
            }
            ThemeMode::Automatic => Some(format!("{}/{}", self.light, self.dark)),
            ThemeMode::PickLight => {
                let candidate = self.themes.get(self.picker_selected)?;
                Some(format!("{candidate}/{}", self.dark))
            }
            ThemeMode::PickDark => {
                let candidate = self.themes.get(self.picker_selected)?;
                Some(format!("{}/{}", self.light, candidate))
            }
        }
    }

    /// 上移（环绕，同 `SelectList`）。
    pub fn move_up(&mut self) {
        let len = self.rows().len();
        if len == 0 {
            return;
        }
        let cursor = self.cursor();
        self.set_cursor(if cursor == 0 { len - 1 } else { cursor - 1 });
    }

    /// 下移（环绕）。
    pub fn move_down(&mut self) {
        let len = self.rows().len();
        if len == 0 {
            return;
        }
        let cursor = self.cursor();
        self.set_cursor(if cursor == len - 1 { 0 } else { cursor + 1 });
    }

    /// Enter：按当前形态推进状态机。
    pub fn activate(&mut self) -> ThemeAction {
        match self.mode {
            ThemeMode::Single => {
                if self.selected == 0 {
                    // 切到自动模式（ref `showAutomaticMenu`）：不落盘。
                    self.mode = ThemeMode::Automatic;
                    self.auto_selected = 2;
                    return ThemeAction::None;
                }
                let Some(theme) = self.themes.get(self.selected - 1).cloned() else {
                    return ThemeAction::None;
                };
                self.current.clone_from(&theme);
                self.setting.clone_from(&theme);
                ThemeAction::Persist(theme)
            }
            ThemeMode::Automatic => match self.auto_selected {
                0 => {
                    self.mode = ThemeMode::PickLight;
                    self.picker_selected = self.theme_index(&self.light.clone());
                    ThemeAction::None
                }
                1 => {
                    self.mode = ThemeMode::PickDark;
                    self.picker_selected = self.theme_index(&self.dark.clone());
                    ThemeAction::None
                }
                // Apply：写 `"<light>/<dark>"` 并回到主列表（ref 的 `done(value)`）。
                2 => {
                    let setting = format!("{}/{}", self.light, self.dark);
                    self.setting.clone_from(&setting);
                    self.done = true;
                    ThemeAction::Persist(setting)
                }
                // Change mode：切回单模（ref 的 `single-mode` 行）。
                _other => {
                    self.mode = ThemeMode::Single;
                    self.selected = self.theme_index(&self.current.clone()) + 1;
                    ThemeAction::None
                }
            },
            ThemeMode::PickLight | ThemeMode::PickDark => {
                let Some(theme) = self.themes.get(self.picker_selected).cloned() else {
                    return ThemeAction::None;
                };
                if self.mode == ThemeMode::PickLight {
                    self.light.clone_from(&theme);
                } else {
                    self.dark.clone_from(&theme);
                }
                self.mode = ThemeMode::Automatic;
                ThemeAction::None
            }
        }
    }

    /// Esc：挑主题时退回自动菜单，其它形态关闭子菜单（ref 的 `cancel()`）。
    pub fn escape(&mut self) -> ThemeAction {
        match self.mode {
            ThemeMode::PickLight | ThemeMode::PickDark => {
                self.mode = ThemeMode::Automatic;
                ThemeAction::None
            }
            ThemeMode::Single | ThemeMode::Automatic => ThemeAction::Close,
        }
    }

    fn theme_index(&self, theme: &str) -> usize {
        self.themes
            .iter()
            .position(|candidate| candidate == theme)
            .unwrap_or(0)
    }

    /// 面板行（不含上下边框）。
    ///
    /// 布局照 `SelectSubmenu`（`components/settings-submenu.ts:59-95`）：
    /// 标题 / 空行 / 描述 / 空行 / 列表 / 空行 / 提示 `  Enter to select · Esc to go back`。
    #[must_use]
    pub fn lines(&self) -> Vec<String> {
        let rows = self.rows();
        let primary = rows
            .iter()
            .map(|(_, label, _)| pi_tui::display_width(label))
            .max()
            .unwrap_or(0);
        let (title, description) = self.heading();
        let mut lines = vec![
            title.to_string(),
            String::new(),
            description.to_string(),
            String::new(),
        ];
        // 自动模式的两行右侧带当前主题值（ref 的 `currentValue`）。
        let value_column = rows
            .iter()
            .enumerate()
            .filter_map(|(index, _)| self.row_value(index))
            .map(pi_tui::display_width)
            .max()
            .unwrap_or(0);
        let cursor = self.cursor();
        // 自动菜单在 ref 里是 `SettingsList`（`label + 值列`，没有 `✓` 标记列）；
        // 单模/挑主题是 `SelectList`（`✓` 标当前项）。两种形态不要混用。
        let show_marker = self.mode != ThemeMode::Automatic;
        for (index, (current, label, description)) in rows.iter().enumerate() {
            let prefix = if index == cursor { "→ " } else { "  " };
            let marker = if show_marker && *current {
                "✓ "
            } else if show_marker {
                "  "
            } else {
                ""
            };
            let pad = primary.saturating_sub(pi_tui::display_width(label));
            let mut base = format!("{prefix}{marker}{label}{}", " ".repeat(pad));
            if let Some(value) = self.row_value(index) {
                let value_pad =
                    " ".repeat(value_column.saturating_sub(pi_tui::display_width(value)));
                base = format!("{base}  {value}{value_pad}");
            }
            match description {
                Some(text) => lines.push(format!("{base}  {text}")),
                None => lines.push(base.trim_end().to_string()),
            }
        }
        lines.push(String::new());
        lines.push("  Enter to select · Esc to go back".to_string());
        lines
    }
}

#[cfg(test)]
mod theme_tests {
    use super::{ThemeAction, ThemeMode, ThemeSubmenu};

    /// T33 golden：`/settings` → Theme 子菜单的 10 行逐字节对齐。
    #[test]
    fn lines_match_t33_submenu() {
        let submenu = ThemeSubmenu::new(
            vec!["dark".to_string(), "light".to_string()],
            "dark".to_string(),
        );
        let expected = [
            "Theme",
            "",
            "Select a theme, or choose Automatic to follow terminal appearance.",
            "",
            "    Automatic  Use separate themes for light and dark terminal appearance",
            "→ ✓ dark",
            "    light",
            "",
            "  Enter to select · Esc to go back",
        ];
        assert_eq!(submenu.lines(), expected);
    }

    /// 自动模式：`theme = "light/dark"` 时直接进自动菜单（ref 构造函数同款），
    /// 四行是 `Light theme` / `Dark theme` / `Apply` / `Change mode`，前两行带当前值。
    #[test]
    fn automatic_mode_menu_matches_reference_shape() {
        let submenu = ThemeSubmenu::new(
            vec!["dark".to_string(), "light".to_string()],
            "light/dark".to_string(),
        );
        assert_eq!(submenu.mode, ThemeMode::Automatic);
        let lines = submenu.lines();
        assert_eq!(lines[0], "Automatic Theme");
        assert!(lines
            .iter()
            .any(|line| line.contains("Light theme") && line.contains("light")));
        assert!(lines
            .iter()
            .any(|line| line.contains("Dark theme") && line.contains("dark")));
        assert!(lines.iter().any(|line| line.contains("Apply")));
        assert!(lines.iter().any(|line| line.contains("Change mode")));
    }

    /// 自动模式的状态机：挑亮主题 → 回自动菜单 → Apply 落盘 `"<light>/<dark>"`；
    /// `Change mode` 回到单模；挑主题时 Esc 只退回自动菜单。
    #[test]
    fn automatic_mode_state_machine() {
        let mut submenu = ThemeSubmenu::new(
            vec!["dark".to_string(), "light".to_string()],
            "dark".to_string(),
        );
        // 单模里选 `Automatic`（第 0 行）：只切模式，不落盘。
        submenu.selected = 0;
        assert_eq!(submenu.activate(), ThemeAction::None);
        assert_eq!(submenu.mode, ThemeMode::Automatic);
        // 进 Light theme 挑选：选中项落在当前 light 主题上。
        submenu.auto_selected = 0;
        assert_eq!(submenu.activate(), ThemeAction::None);
        assert_eq!(submenu.mode, ThemeMode::PickLight);
        // 挑 `dark`（下标 0）作为"亮"主题再返回。
        submenu.picker_selected = 0;
        assert_eq!(submenu.activate(), ThemeAction::None);
        assert_eq!(submenu.mode, ThemeMode::Automatic);
        assert_eq!(submenu.light, "dark");
        assert_eq!(submenu.dark, "dark");
        // Apply：落盘形态是 `"<light>/<dark>"`。
        submenu.auto_selected = 2;
        assert_eq!(
            submenu.activate(),
            ThemeAction::Persist("dark/dark".to_string())
        );
        assert!(submenu.done, "Apply 之后应关闭子菜单（Save and go back）");
        // Change mode 回到单模，选中项落在当前主题上。
        submenu.mode = ThemeMode::Automatic;
        submenu.auto_selected = 3;
        assert_eq!(submenu.activate(), ThemeAction::None);
        assert_eq!(submenu.mode, ThemeMode::Single);
        // Esc 语义：挑主题时退回自动菜单，其它形态关闭。
        submenu.mode = ThemeMode::PickDark;
        assert_eq!(submenu.escape(), ThemeAction::None);
        assert_eq!(submenu.mode, ThemeMode::Automatic);
        assert_eq!(submenu.escape(), ThemeAction::Close);
    }

    /// 预览：光标在哪一行就返回哪一行的主题设置串（ref 的 `onThemePreview`）。
    #[test]
    fn preview_follows_the_cursor() {
        let mut submenu = ThemeSubmenu::new(
            vec!["dark".to_string(), "light".to_string()],
            "dark".to_string(),
        );
        // 单模：`Automatic` 功能行没有可预览主题，主题行给出主题名。
        submenu.selected = 0;
        assert_eq!(submenu.preview(), None);
        submenu.selected = 2;
        assert_eq!(submenu.preview(), Some("light".to_string()));
        // 自动：给出 `"<light>/<dark>"`。
        submenu.mode = ThemeMode::Automatic;
        submenu.light = "light".to_string();
        submenu.dark = "dark".to_string();
        assert_eq!(submenu.preview(), Some("light/dark".to_string()));
        // 挑"暗"主题：把候选主题填进 dark 那一半。
        submenu.mode = ThemeMode::PickDark;
        submenu.picker_selected = 1;
        assert_eq!(submenu.preview(), Some("light/light".to_string()));
    }

    /// 单模选中主题 ⇒ 立即落盘该主题名（ref `SelectSubmenu` 的 onSelect）。
    #[test]
    fn single_mode_persists_the_selected_theme() {
        let mut submenu = ThemeSubmenu::new(
            vec!["dark".to_string(), "light".to_string()],
            "dark".to_string(),
        );
        submenu.selected = 2;
        assert_eq!(
            submenu.activate(),
            ThemeAction::Persist("light".to_string())
        );
        assert_eq!(submenu.current, "light");
    }

    /// 选中项默认落在当前主题；上下移动环绕。
    #[test]
    fn selection_starts_at_current_and_wraps() {
        let mut submenu = ThemeSubmenu::new(
            vec!["dark".to_string(), "light".to_string()],
            "light".to_string(),
        );
        assert_eq!(submenu.selected, 2, "light 在 Automatic 之后的第 2 项");
        submenu.move_down();
        assert_eq!(submenu.selected, 0, "末项下移应环绕到 Automatic");
        submenu.move_up();
        assert_eq!(submenu.selected, 2, "首项上移应环绕到末项");
    }
}

/// `/settings` → Warnings 子菜单（ref `settings-selector.ts:136-176` 的 `WarningSettingsSubmenu`）。
///
/// 只有一个条目 `anthropic-extra-usage`（`values: ["true","false"]`），当前值取
/// `warnings.anthropicExtraUsage ?? true`；子菜单**没有搜索框**（`SettingsList` 未传 `enableSearch`），
/// 因此没有 `>` 行，提示是 `  Enter/Space to change · Esc to cancel`（`settings-list.ts:314-322` 的非搜索分支）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WarningsSubmenu {
    /// `warnings.anthropicExtraUsage`（缺省 `true`，ref `:152`）。
    pub anthropic_extra_usage: bool,
}

impl WarningsSubmenu {
    /// 新建（默认 `true`）。
    #[must_use]
    pub fn new(anthropic_extra_usage: bool) -> Self {
        Self {
            anthropic_extra_usage,
        }
    }

    /// 切换并返回新值（ref `:161-166` 的 onChange）。
    pub fn toggle(&mut self) -> bool {
        self.anthropic_extra_usage = !self.anthropic_extra_usage;
        self.anthropic_extra_usage
    }

    /// 面板行（不含上下边框）。
    #[must_use]
    pub fn lines(&self) -> Vec<String> {
        const LABEL: &str = "Anthropic extra usage";
        const DESCRIPTION: &str = "Warn when Anthropic subscription auth may use paid extra usage";
        let value = if self.anthropic_extra_usage {
            "true"
        } else {
            "false"
        };
        let mut lines = vec![
            format!("→ {LABEL}  {value}"),
            String::new(),
            format!("  {DESCRIPTION}"),
            String::new(),
            "  Enter/Space to change · Esc to cancel".to_string(),
        ];
        // 只有一条、必然放得下 ⇒ 不出现 `(i/n)`（ref `:166-169` 的条件不成立）。
        lines.shrink_to_fit();
        lines
    }
}

#[cfg(test)]
mod warnings_tests {
    use super::WarningsSubmenu;

    /// T34 golden：Warnings 子菜单 5 行逐字节对齐。
    #[test]
    fn lines_match_t34_submenu() {
        let submenu = WarningsSubmenu::new(true);
        let expected = [
            "→ Anthropic extra usage  true",
            "",
            "  Warn when Anthropic subscription auth may use paid extra usage",
            "",
            "  Enter/Space to change · Esc to cancel",
        ];
        assert_eq!(submenu.lines(), expected);
    }

    /// 切换：true → false → true，且行内值同步变化。
    #[test]
    fn toggle_flips_value_and_line() {
        let mut submenu = WarningsSubmenu::new(true);
        assert!(!submenu.toggle());
        assert!(
            submenu.lines()[0].ends_with("false"),
            "{:?}",
            submenu.lines()
        );
        assert!(submenu.toggle());
        assert!(
            submenu.lines()[0].ends_with("true"),
            "{:?}",
            submenu.lines()
        );
    }
}

/// `/settings` → `Default thinking level per model` 的两步子菜单（P7-7c3d）。
///
/// 规格来自 ref `settings-selector.ts:589-690`（`submenu: SteppedSubmenu([model, level], …, {loop:true})`）：
/// - 第 1 步：标题 `Per-Model Thinking Level`、描述 `Step 1/2 · Select a model to configure`，
///   列表项 label = `<id> [<provider>]`，可搜索（有 `>` 行，提示 `  Type to filter · Enter to select · Esc to go back`）；
/// - 第 2 步：标题 `Thinking Level for <id> [<provider>]`、描述
///   `Step 2/2 · Select default thinking level for this model`，列表项 `${current?"✓ ":"  "}${level}` + 描述
///   （非 reasoning 模型只有 `off` 一级，`THINKING_DESCRIPTIONS` 里 `off`= `No reasoning`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelThinkingSubmenu {
    /// 可选模型（含各自支持的档位与当前的每模型覆盖）。
    pub models: Vec<ModelThinkingEntry>,
    /// 第 1 步搜索框内容。
    pub query: String,
    /// 第 1 步选中下标。
    pub selected: usize,
    /// 已进入第 2 步时记录选中的模型下标。
    pub step: Option<usize>,
    /// 第 2 步的选中下标（档位列表 + 可选的 `(clear override)` 行）。
    pub level_selected: usize,
}

/// 第 2 步需要的模型信息（档位集合、当前覆盖值）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelThinkingEntry {
    /// 模型 id。
    pub id: String,
    /// provider 名。
    pub provider: String,
    /// 该模型支持的档位（`thinking_selector::supported_levels` 的结果）。
    pub levels: Vec<&'static str>,
    /// `settings.modelThinkingLevels["provider/modelId"]` 的当前值。
    pub override_level: Option<String>,
}

/// 第 2 步选中后的落盘动作。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelThinkingAction {
    /// 写 `modelThinkingLevels["<provider>/<id>"] = level`。
    SetLevel {
        /// provider 名。
        provider: String,
        /// 模型 id。
        model: String,
        /// 选中的档位。
        level: String,
    },
    /// 删除该模型的覆盖（ref 的 `CLEAR_OVERRIDE_VALUE`）。
    ClearOverride {
        /// provider 名。
        provider: String,
        /// 模型 id。
        model: String,
    },
}

impl ModelThinkingSubmenu {
    /// 新建（只有一步可选模型）。
    #[must_use]
    pub fn new(models: Vec<ModelThinkingEntry>) -> Self {
        Self {
            models,
            query: String::new(),
            selected: 0,
            step: None,
            level_selected: 0,
        }
    }

    /// 第 1 步的过滤结果（大小写无关子串，匹配 id/provider）。
    #[must_use]
    pub fn filtered_indices(&self) -> Vec<usize> {
        let query = self.query.trim().to_lowercase();
        if query.is_empty() {
            return (0..self.models.len()).collect();
        }
        self.models
            .iter()
            .enumerate()
            .filter(|(_, entry)| {
                entry.id.to_lowercase().contains(&query)
                    || entry.provider.to_lowercase().contains(&query)
            })
            .map(|(i, _)| i)
            .collect()
    }

    /// 描述文字（第 1 步查搜索框，第 2 步忽略）。
    pub fn push(&mut self, ch: char) {
        if self.step.is_none() {
            self.query.push(ch);
            self.selected = 0;
        }
    }

    /// 删除搜索框末字符。
    pub fn pop(&mut self) {
        if self.step.is_none() {
            self.query.pop();
            self.selected = 0;
        }
    }

    /// 第 2 步的行数：档位个数 + （有覆盖时）一行 `(clear override)`。
    fn level_row_count(&self) -> usize {
        let Some(index) = self.step else {
            return 0;
        };
        let Some(entry) = self.models.get(index) else {
            return 0;
        };
        entry.levels.len() + usize::from(entry.override_level.is_some())
    }

    /// 上移（环绕）。
    pub fn move_up(&mut self) {
        if self.step.is_none() {
            let len = self.filtered_indices().len();
            if len == 0 {
                return;
            }
            self.selected = if self.selected == 0 {
                len - 1
            } else {
                self.selected - 1
            };
            return;
        }
        let len = self.level_row_count();
        if len == 0 {
            return;
        }
        self.level_selected = if self.level_selected == 0 {
            len - 1
        } else {
            self.level_selected - 1
        };
    }

    /// 下移（环绕）。
    pub fn move_down(&mut self) {
        if self.step.is_none() {
            let len = self.filtered_indices().len();
            if len == 0 {
                return;
            }
            self.selected = if self.selected == len - 1 {
                0
            } else {
                self.selected + 1
            };
            return;
        }
        let len = self.level_row_count();
        if len == 0 {
            return;
        }
        self.level_selected = if self.level_selected == len - 1 {
            0
        } else {
            self.level_selected + 1
        };
    }

    /// Enter：第 1 步进第 2 步；第 2 步返回落盘动作（ref `:648-670` 的 `onSelect`）。
    pub fn activate(&mut self) -> Option<ModelThinkingAction> {
        if self.step.is_none() {
            let indices = self.filtered_indices();
            if let Some(&index) = indices.get(self.selected) {
                self.step = Some(index);
                self.selected = 0;
                self.level_selected = self
                    .models
                    .get(index)
                    .and_then(|entry| {
                        let current = entry.override_level.as_deref()?;
                        entry.levels.iter().position(|level| *level == current)
                    })
                    .unwrap_or(0);
            }
            return None;
        }
        let index = self.step?;
        let entry = self.models.get(index)?.clone();
        // 最后一行是 `(clear override)`（仅当已有覆盖时存在）。
        if entry.override_level.is_some() && self.level_selected >= entry.levels.len() {
            return Some(ModelThinkingAction::ClearOverride {
                provider: entry.provider,
                model: entry.id,
            });
        }
        let level = entry.levels.get(self.level_selected)?;
        Some(ModelThinkingAction::SetLevel {
            provider: entry.provider,
            model: entry.id,
            level: (*level).to_string(),
        })
    }

    /// Esc：第 2 步回第 1 步；第 1 步返回 `false` 表示交给外层关闭子菜单。
    pub fn back(&mut self) -> bool {
        if self.step.is_some() {
            self.step = None;
            self.selected = 0;
            self.level_selected = 0;
            true
        } else {
            false
        }
    }

    /// 面板行（不含上下边框）。
    #[must_use]
    pub fn lines(&self) -> Vec<String> {
        match self.step {
            None => {
                let mut lines = vec![
                    "Per-Model Thinking Level".to_string(),
                    String::new(),
                    "Step 1/2 · Select a model to configure".to_string(),
                    String::new(),
                    if self.query.is_empty() {
                        ">".to_string()
                    } else {
                        format!("> {}", self.query)
                    },
                    String::new(),
                ];
                let indices = self.filtered_indices();
                if indices.is_empty() {
                    lines.push("  No matching models".to_string());
                } else {
                    for (pos, index) in indices.iter().enumerate() {
                        let entry = &self.models[*index];
                        let prefix = if pos == self.selected { "→ " } else { "  " };
                        lines.push(format!("{prefix}{} [{}]", entry.id, entry.provider));
                    }
                }
                lines.push(String::new());
                lines.push("  Type to filter · Enter to select · Esc to go back".to_string());
                lines
            }
            Some(index) => {
                let entry = &self.models[index];
                let mut lines = vec![
                    format!("Thinking Level for {} [{}]", entry.id, entry.provider),
                    String::new(),
                    "Step 2/2 · Select default thinking level for this model".to_string(),
                    String::new(),
                ];
                // 主列宽：ref 的 `SUBMENU_SELECT_LIST_LAYOUT` 写 12，但 SelectList 会把 label 前的
                // 2 列标记**算进**主列，于是实际留给 label 的是 10（T35 golden：`→   off` 后共 7 空格
                // = pad 5 + 分隔 2）。
                const PRIMARY: usize = 10;
                for (row, level) in entry.levels.iter().enumerate() {
                    let marker = if entry.override_level.as_deref() == Some(*level) {
                        "✓ "
                    } else {
                        "  "
                    };
                    let label = format!("{marker}{level}");
                    let pad = PRIMARY.saturating_sub(pi_tui::display_width(&label));
                    let prefix = if row == self.level_selected {
                        "→ "
                    } else {
                        "  "
                    };
                    lines.push(format!(
                        "{prefix}{label}{}  {}",
                        " ".repeat(pad),
                        crate::thinking_selector::level_description(level)
                    ));
                }
                // 已有覆盖时追加 `(clear override)`（ref `:648-656`）。
                if let Some(current) = entry.override_level.as_deref() {
                    let prefix = if self.level_selected >= entry.levels.len() {
                        "→ "
                    } else {
                        "  "
                    };
                    lines.push(format!(
                        "{prefix}  (clear override)  Revert to global default ({current} → default)"
                    ));
                }
                lines.push(String::new());
                lines.push("  Enter to select · Esc to go back".to_string());
                lines
            }
        }
    }
}

#[cfg(test)]
mod model_thinking_tests {
    use super::{ModelThinkingAction, ModelThinkingEntry, ModelThinkingSubmenu};

    fn entry(levels: Vec<&'static str>, override_level: Option<&str>) -> ModelThinkingEntry {
        ModelThinkingEntry {
            id: "mock-model".to_string(),
            provider: "openai-completions".to_string(),
            levels,
            override_level: override_level.map(ToString::to_string),
        }
    }

    fn submenu() -> ModelThinkingSubmenu {
        ModelThinkingSubmenu::new(vec![entry(vec!["off"], None)])
    }

    /// T35 第 1 步 golden（10 行）逐字节对齐。
    #[test]
    fn step1_matches_t35() {
        let expected = [
            "Per-Model Thinking Level",
            "",
            "Step 1/2 · Select a model to configure",
            "",
            ">",
            "",
            "→ mock-model [openai-completions]",
            "",
            "  Type to filter · Enter to select · Esc to go back",
        ];
        assert_eq!(submenu().lines(), expected);
    }

    /// T35 第 2 步 golden（8 行）逐字节对齐：只有 `off` 一档、主列 12 宽。
    #[test]
    fn step2_matches_t35() {
        let mut sub = submenu();
        assert_eq!(sub.activate(), None, "第 1 步 Enter 只进第 2 步");
        let expected = [
            "Thinking Level for mock-model [openai-completions]",
            "",
            "Step 2/2 · Select default thinking level for this model",
            "",
            "→   off       No reasoning",
            "",
            "  Enter to select · Esc to go back",
        ];
        assert_eq!(sub.lines(), expected);
    }

    /// 第 2 步 Enter 返回落盘动作；Esc 从第 2 步退回第 1 步。
    #[test]
    fn activate_and_back() {
        let mut sub = submenu();
        sub.activate();
        assert_eq!(
            sub.activate(),
            Some(ModelThinkingAction::SetLevel {
                provider: "openai-completions".to_string(),
                model: "mock-model".to_string(),
                level: "off".to_string(),
            })
        );
        assert!(sub.back(), "第 2 步 Esc 应退回第 1 步");
        assert!(!sub.back(), "第 1 步 Esc 应交回外层");
        assert_eq!(sub.lines()[0], "Per-Model Thinking Level");
    }

    /// 推理模型：第 2 步列出全部档位、`✓` 标当前覆盖，末尾追加 `(clear override)`；
    /// 选中它返回删除动作（ref `settings-selector.ts:648-670`）。
    #[test]
    fn reasoning_model_lists_levels_and_clear_override() {
        let mut sub = ModelThinkingSubmenu::new(vec![entry(
            vec!["off", "low", "medium", "high"],
            Some("medium"),
        )]);
        sub.activate();
        let lines = sub.lines();
        assert!(
            lines.iter().any(|line| line.contains("✓ medium")),
            "{lines:?}"
        );
        assert!(
            lines.iter().any(|line| line.contains("(clear override)")),
            "{lines:?}"
        );
        // 默认选中项落在当前覆盖档位上（`medium` 是第 2 档 ⇒ 下标 2）。
        assert_eq!(sub.level_selected, 2);
        assert_eq!(
            sub.activate(),
            Some(ModelThinkingAction::SetLevel {
                provider: "openai-completions".to_string(),
                model: "mock-model".to_string(),
                level: "medium".to_string(),
            })
        );
        // 移到最后一行（clear override）再回车 ⇒ 删覆盖。
        for _ in 0..2 {
            sub.move_down();
        }
        assert_eq!(
            sub.activate(),
            Some(ModelThinkingAction::ClearOverride {
                provider: "openai-completions".to_string(),
                model: "mock-model".to_string(),
            })
        );
    }
}

/// `/resume` 会话选择器（P7-7d1：**只做首屏 + 空列表**）。
///
/// 规格来源 `modes/interactive/components/session-selector.ts`：
/// - 布局 `buildBaseLayout:742-755`：空行 → 顶部边框 → 空行 → 头部 → 空行 → 内容 → 空行 → 底部边框；
/// - 头部 `SessionSelectorHeader.render:150-189`：第 1 行 `左标题 + 空格 + 右状态`，
///   第 2/3 行是两条提示（`tab scope · re:<pattern> regex · "phrase" exact` /
///   `ctrl+s sort · ctrl+n named · ctrl+d delete · ctrl+p path (off) · ctrl+r rename`）；
/// - 空列表文案（T36 golden）：`  No sessions in current folder. Press Tab to view all.`。
///
/// 会话列表里的一行（`/resume`）。
///
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionRow {
    /// 会话文件路径（`/resume` 选中后要用它重放并接管写入）。
    pub path: std::path::PathBuf,
    /// 会话 id（header 的 `id`；搜索文本的第一段，ref `session-selector-search.ts:29-31`）。
    pub id: String,
    /// 会话名（`session_info` 条目的 `name`；有名字时列表显示名字而不是首条消息）。
    pub name: Option<String>,
    /// 摘要：第一条**用户**消息的文本；没有则 `None`（渲染成 `(no messages)`）。
    pub summary: Option<String>,
    /// 全部 user/assistant 消息文本（空格连接），仅供搜索用
    /// （ref `session-manager.ts:876` 的 `allMessagesText`）。
    ///
    /// 扫描时顺带累积——`scan_sessions` 本来就要逐行解析每份会话，
    /// 多存一份文本的额外开销只是内存（ref 同样这么做）。
    pub all_messages_text: String,
    /// 会话所属工作目录（`All` 作用域下显示，经 `shorten_path`）。
    pub cwd: String,
    /// 消息条数（`"type":"message"` 的行数）。
    pub message_count: usize,
    /// 最后修改时间（毫秒时间戳，用于相对时间）。
    pub modified_ms: u128,
}

/// 相对时间（ref `session-selector.ts:35-52` 的 `formatSessionDate`）。
#[must_use]
pub fn format_session_age(now_ms: u128, then_ms: u128) -> String {
    let diff_ms = now_ms.saturating_sub(then_ms);
    let mins = diff_ms / 60_000;
    let hours = diff_ms / 3_600_000;
    let days = diff_ms / 86_400_000;
    if mins < 1 {
        "now".to_string()
    } else if mins < 60 {
        format!("{mins}m")
    } else if hours < 24 {
        format!("{hours}h")
    } else if days < 7 {
        format!("{days}d")
    } else if days < 30 {
        format!("{}w", days / 7)
    } else if days < 365 {
        format!("{}mo", days / 30)
    } else {
        format!("{}y", days / 365)
    }
}

/// 把绝对路径缩成 `~/…`（ref `session-selector.ts:24-33` 的 `shortenPath`）。
#[must_use]
pub fn shorten_path(path: &str, home: &str) -> String {
    if !home.is_empty() {
        if path == home {
            return "~".to_string();
        }
        if let Some(rest) = path.strip_prefix(home) {
            if rest.starts_with('/') {
                return format!("~{rest}");
            }
        }
    }
    path.to_string()
}

#[derive(Debug, Clone, PartialEq, Eq)]
/// `/scoped-models` 的面板（ref `scoped-models-selector.ts:97-220` 的精简版）。
///
/// 全量语义在 `pi_tui::scoped_models`（纯函数，9 项表驱动用例）；这里只做**交互状态**
/// 与渲染：`disabled` 是当前未启用的 id 集合（`None` 表示"正在全关"这种中间态不需要，
/// 用 `enabled: EnabledIds` 直接存 ref 的表示）。
///
/// 按键（对齐 ref `:222-320`）：
/// - `↑/↓` 移动选中项
/// - `空格` 切换当前项启用
/// - `ctrl+a` 全开、`ctrl+d` 全关（ref `:299-313` 的 enableAll/clearAll）
/// - `ctrl+↑/ctrl+↓` 在启用列表内上移/下移（决定 Ctrl+P 顺序，ref `:314-320` 的 `move`）
/// - `ctrl+s` 落盘到 settings（ref 的 `app.models.save`）
pub struct ScopedModelsSelector {
    /// 全部可用模型（`provider`/`id`/`name`），`provider/id` 是唯一键。
    pub all: Vec<ScopedModelRow>,
    /// 启用集合（`None` = 全部启用）。
    pub enabled: pi_tui::scoped_models::EnabledIds,
    /// 选中下标（按**过滤后**的显示顺序）。
    pub selected: usize,
    /// 已落盘提示（`ctrl+s` 后置位）。
    pub persisted: bool,
    /// 搜索框内容（ref 的 `searchInput`）。
    pub search: String,
}

/// 面板里的一行模型（ref `ModelItem`，`scoped-models-selector.ts:83-87`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopedModelRow {
    /// `provider/id`（唯一键）。
    pub full_id: String,
    /// 裸模型 id（显示用）。
    pub id: String,
    pub provider: String,
    /// 显示名（缺省与 `id` 相同）。
    pub name: String,
    /// 是否在**可用**集合里（ref 用 `item.model === undefined` 表示不可用）。
    ///
    /// 显式 `enabledModels` 里可能有当前不可用的条目（provider 被删/凭据过期），
    /// ref 把它们标 `[unavailable]` 并画删除线，而不是隐藏（`:263-266`）。
    pub available: bool,
}

/// 分页可见行数（ref `scoped-models-selector.ts:141` 的 `maxVisible = 8`）。
const MAX_VISIBLE: usize = 8;

/// 键位提示文本（ref 的 `keyDisplayText`，`:207-214` 的拼装顺序）。
///
/// 与 TS 版实测逐字一致（`/scoped-models` 面板末行）：
/// `Enter toggle · Ctrl+A all · Ctrl+X clear · Ctrl+P provider · Alt+Up/Alt+Down reorder · Ctrl+S save`
const KEY_HINTS: &str = "Enter toggle · Ctrl+A all · Ctrl+X clear · Ctrl+P provider · \
Alt+Up/Alt+Down reorder · Ctrl+S save";

impl ScopedModelsSelector {
    /// 由可用模型与当前启用集合构造。
    ///
    /// `enabled` 里出现、但不在 `all` 里的 id 会补成 `available: false` 的行，
    /// 与 ref 一致（`:194-198` 的 `unavailableCount` 需要它们存在）。
    #[must_use]
    pub fn new(all: Vec<ScopedModelRow>, enabled: pi_tui::scoped_models::EnabledIds) -> Self {
        let mut rows = all;
        if let Some(list) = &enabled {
            for id in list {
                if !rows.iter().any(|row| row.full_id == *id) {
                    let (provider, model_id) = id.split_once('/').unwrap_or(("", id.as_str()));
                    rows.push(ScopedModelRow {
                        full_id: id.clone(),
                        id: model_id.to_string(),
                        provider: provider.to_string(),
                        name: model_id.to_string(),
                        available: false,
                    });
                }
            }
        }
        Self {
            all: rows,
            enabled,
            selected: 0,
            persisted: false,
            search: String::new(),
        }
    }

    /// 全部 id（`all` 的顺序，供纯函数 `scoped_models` 用）。
    #[must_use]
    pub fn all_ids(&self) -> Vec<String> {
        self.all.iter().map(|row| row.full_id.clone()).collect()
    }

    /// 显示顺序（已启用的按列表顺序在前；ref `getSortedIds`）。
    #[must_use]
    pub fn order(&self) -> Vec<String> {
        pi_tui::scoped_models::sorted_ids(&self.enabled, &self.all_ids())
    }

    /// 过滤 + 排序后的行（ref `refresh()` 的 `filteredItems`，`:222-238`）。
    ///
    /// 搜索文本口径照 `model-search.ts:6-10` 的 `getModelSearchText`：
    /// `id provider provider/id provider id name`（重复 provider 是上游原样）。
    #[must_use]
    pub fn filtered(&self) -> Vec<ScopedModelRow> {
        let by_id: std::collections::HashMap<&str, &ScopedModelRow> = self
            .all
            .iter()
            .map(|row| (row.full_id.as_str(), row))
            .collect();
        let ordered: Vec<ScopedModelRow> = self
            .order()
            .into_iter()
            .filter_map(|id| by_id.get(id.as_str()).map(|row| (*row).clone()))
            .collect();
        let needle = self.search.trim();
        if needle.is_empty() {
            return ordered;
        }
        pi_tui::fuzzy::fuzzy_filter(&ordered, needle, |row| {
            let name = if row.name.is_empty() {
                String::new()
            } else {
                format!(" {}", row.name)
            };
            format!(
                "{} {} {}/{} {} {}{}",
                row.id, row.provider, row.provider, row.id, row.provider, row.id, name
            )
        })
    }

    /// 当前选中的行。
    #[must_use]
    pub fn selected_row(&self) -> Option<ScopedModelRow> {
        self.filtered().get(self.selected).cloned()
    }

    /// 当前选中的 id。
    #[must_use]
    pub fn selected_id(&self) -> Option<String> {
        self.selected_row().map(|row| row.full_id)
    }

    /// 上移选中项（**循环**，ref `:296-303`：从 0 跳到末尾）。
    pub fn move_up(&mut self) {
        let len = self.filtered().len();
        if len == 0 {
            return;
        }
        self.selected = if self.selected == 0 {
            len - 1
        } else {
            self.selected - 1
        };
    }

    /// 下移选中项（**循环**，ref `:305-312`）。
    pub fn move_down(&mut self) {
        let len = self.filtered().len();
        if len == 0 {
            return;
        }
        self.selected = if self.selected + 1 == len {
            0
        } else {
            self.selected + 1
        };
    }

    /// 切换当前项（**Enter**，ref `:331-341` 用的是 `tui.select.confirm`）。
    ///
    /// 注意：ref 的 `tui.select.confirm` 是 `enter`，空格键会**落进搜索框**
    /// （`:406-408` 的 fallthrough）。上一版把空格当切换键，与 TS 实测不符。
    pub fn toggle_selected(&mut self) {
        if let Some(id) = self.selected_id() {
            self.enabled = pi_tui::scoped_models::toggle(&self.enabled, &self.all_ids(), &id);
            self.persisted = false;
        }
    }

    /// 全开（`ctrl+a`）。搜索框非空时只对**过滤结果**生效（ref `:345-352`）。
    pub fn enable_all(&mut self) {
        let targets = self.targets();
        self.enabled =
            pi_tui::scoped_models::enable_all(&self.enabled, &self.all_ids(), targets.as_deref());
        self.persisted = false;
    }

    /// 全关（`ctrl+x`）。搜索框非空时只对**过滤结果**生效（ref `:355-362`）。
    pub fn clear_all(&mut self) {
        let targets = self.targets();
        self.enabled =
            pi_tui::scoped_models::clear_all(&self.enabled, &self.all_ids(), targets.as_deref());
        self.persisted = false;
    }

    /// 当前搜索框非空时，操作范围限定为过滤结果（ref 的 `targetIds`）。
    fn targets(&self) -> Option<Vec<String>> {
        if self.search.trim().is_empty() {
            return None;
        }
        Some(self.filtered().into_iter().map(|row| row.full_id).collect())
    }

    /// 切换当前项所属 provider 的全部模型（`ctrl+p`，ref `:364-382`）。
    pub fn toggle_provider(&mut self) {
        let Some(row) = self.selected_row() else {
            return;
        };
        let provider = row.provider.clone();
        let provider_ids: Vec<String> = self
            .all
            .iter()
            .filter(|item| item.provider == provider)
            .map(|item| item.full_id.clone())
            .collect();
        if provider_ids.is_empty() {
            return;
        }
        let all_on = provider_ids
            .iter()
            .all(|id| pi_tui::scoped_models::is_enabled(&self.enabled, id));
        let all_ids = self.all_ids();
        self.enabled = if all_on {
            pi_tui::scoped_models::clear_all(&self.enabled, &all_ids, Some(&provider_ids))
        } else {
            pi_tui::scoped_models::enable_all(&self.enabled, &all_ids, Some(&provider_ids))
        };
        self.persisted = false;
    }

    /// 在启用列表内移动当前项（`alt+↑/↓`，决定 Ctrl+P 顺序；ref `:318-329`）。
    pub fn reorder_selected(&mut self, delta: isize) {
        let Some(id) = self.selected_id() else {
            return;
        };
        if !pi_tui::scoped_models::is_enabled(&self.enabled, &id) {
            return;
        }
        let before = self.enabled.clone();
        self.enabled = pi_tui::scoped_models::move_item(&self.enabled, &id, delta);
        if self.enabled != before {
            // ref 同步移动选中下标（`:324`），否则连按会来回跳。
            #[expect(
                clippy::cast_possible_wrap,
                reason = "渲染坐标来自有界列宽，取值范围远小于 i64 上限"
            )]
            let next = self.selected as isize + delta;
            if next >= 0 {
                #[expect(
                    clippy::cast_sign_loss,
                    reason = "上一行已保证非负（clamp 到 0..=宽度）"
                )]
                {
                    self.selected = next as usize;
                }
            }
            self.persisted = false;
        }
    }

    /// 追加搜索字符（ref 把其余按键全交给 `searchInput`，`:406-408`）。
    pub fn push_search(&mut self, ch: char) {
        self.search.push(ch);
        self.selected = 0;
    }

    /// 退格（删除搜索框末尾一个字符）。
    pub fn pop_search(&mut self) -> bool {
        if self.search.pop().is_some() {
            self.selected = 0;
            true
        } else {
            false
        }
    }

    /// 面板行（边框由 `open_panel` 画，这里只出内容）。
    ///
    /// 版式对齐 TS 版实测（`/scoped-models` on Pi v0.87.1，100×30）：
    /// 标题、`Session-only.`、空行、搜索框、空行、可见行、`(n/total)`、
    /// 空行、`Model Name:`、空行、按键提示 + `· n/total enabled`。
    #[must_use]
    pub fn lines(&self) -> Vec<String> {
        let filtered = self.filtered();
        let total = self.all.len();
        let mut out = vec![
            " Model Configuration".to_string(),
            " Session-only. Ctrl+S to save to settings.".to_string(),
            String::new(),
            format!("> {}", self.search),
            String::new(),
        ];
        if filtered.is_empty() {
            out.push("  No matching models".to_string());
            return out;
        }
        let selected = self.selected.min(filtered.len() - 1);
        let start = selected
            .saturating_sub(MAX_VISIBLE / 2)
            .min(filtered.len().saturating_sub(MAX_VISIBLE));
        let end = (start + MAX_VISIBLE).min(filtered.len());
        for (index, row) in filtered.iter().enumerate().take(end).skip(start) {
            let marker = if index == selected { "→ " } else { "  " };
            let status = if pi_tui::scoped_models::is_enabled(&self.enabled, &row.full_id) {
                "✓ "
            } else {
                "  "
            };
            let label = if row.available {
                row.name.clone()
            } else {
                format!("{} [unavailable]", row.name)
            };
            out.push(format!("{marker}{status}{label} [{}]", row.provider));
        }
        if start > 0 || end < filtered.len() {
            out.push(format!("  ({}/{})", selected + 1, filtered.len()));
        }
        if let Some(row) = filtered.get(selected) {
            out.push(String::new());
            out.push(format!(
                "  Model Name: {}",
                if row.available {
                    row.name.clone()
                } else {
                    "Model unavailable".to_string()
                }
            ));
        }
        out.push(String::new());
        let (enabled_count, _, all_enabled) =
            pi_tui::scoped_models::footer_counts(&self.enabled, &self.all_ids());
        let count_text = if all_enabled {
            "all enabled".to_string()
        } else {
            format!("{enabled_count}/{total} enabled")
        };
        let mut footer = format!("  {KEY_HINTS}");
        if self.persisted {
            footer.push_str(" (saved)");
        }
        out.push(footer);
        out.push(format!("· {count_text}"));
        out
    }
}

/// `/fork` 的可分叉用户消息（ref `interactive-mode.ts:5342` 的
/// `session.getUserMessagesForForking()`：`{entryId, text}` 列表，按**时间顺序**）。
#[derive(Debug, Clone)]
pub struct ForkRow {
    /// 条目 id（`fork` 的目标）。
    pub id: String,
    /// 消息正文（列表里显示、选中后回填编辑器）。
    pub text: String,
}

/// `/fork` 的用户消息选择器（ref `user-message-selector.ts:34-60` 的精简版）。
///
/// 版式：` Select a message to fork from` 标题 + 每条消息一行（`→ ` 标选中），
/// 默认选中**最新**一条（ref `:5349` 的 `initialSelectedId = 最后一条`）。
#[derive(Debug, Clone, Default)]
pub struct ForkSelector {
    /// 可选消息（时间顺序）。
    pub rows: Vec<ForkRow>,
    /// 选中下标。
    pub selected: usize,
}

impl ForkSelector {
    /// 由 `(id, text)` 列表构造；默认选中最后一条。
    #[must_use]
    pub fn new(rows: Vec<ForkRow>) -> Self {
        let selected = rows.len().saturating_sub(1);
        Self { rows, selected }
    }

    /// 面板行（标题 + 每条一行）。
    ///
    /// **不做截断**：面板渲染层（`TuiState::open_panel` → `render_all`）会按终端宽度
    /// 统一裁剪，这里再截一次会与那边的口径打架（F58 的教训）。
    #[must_use]
    pub fn lines(&self) -> Vec<String> {
        let mut out = vec![" Select a message to fork from".to_string(), String::new()];
        if self.rows.is_empty() {
            out.push("  No messages to fork from".to_string());
            return out;
        }
        for (index, row) in self.rows.iter().enumerate() {
            let marker = if index == self.selected { "→ " } else { "  " };
            // 正文压成单行（换行/制表换成空格），再按宽度截断。
            let flat = row.text.split_whitespace().collect::<Vec<_>>().join(" ");
            out.push(format!("{marker}{flat}"));
        }
        out
    }

    /// 上移。
    pub fn move_up(&mut self) {
        self.selected = self.selected.saturating_sub(1);
    }

    /// 下移。
    pub fn move_down(&mut self) {
        if self.selected + 1 < self.rows.len() {
            self.selected += 1;
        }
    }

    /// 当前选中的条目 id。
    #[must_use]
    pub fn selected_id(&self) -> Option<&str> {
        self.rows.get(self.selected).map(|row| row.id.as_str())
    }
}

pub struct ResumeSelector {
    /// 搜索框内容（ref `session-selector.ts:292` 的 `searchInput`）。
    ///
    /// 语义见 `parse_query`：空 = 全部、`re:<pattern>` = 正则、引号 = 短语精确匹配。
    pub search: String,
    /// 是否 `All` 作用域（`Tab` 切换；false = `Current Folder`）。
    pub all_scopes: bool,
    /// 排序模式（ref `session-selector.ts` 的 `Sort: Threaded | Recent`，`ctrl+s` 切换）。
    pub sort_recent: bool,
    /// 是否显示完整路径（`ctrl+p`，头部提示 `path (on|off)`）。
    pub show_path: bool,
    /// 名称过滤是否只看命名会话（`ctrl+n`，头部 `Name: All | Named`）。
    pub named_only: bool,
    /// 重命名模式（`ctrl+r`）下的输入文本；`None` = 不在重命名模式。
    pub rename: Option<String>,
    /// 是否处于删除确认态（`ctrl+d`，ref `session-selector.ts:543-557`）。
    pub confirming_delete: bool,
    /// 已加载的会话（`All` 作用域用；`Current Folder` 按 `cwd` 过滤）。
    pub sessions: Vec<SessionRow>,
    /// 当前会话的 `cwd`（`Current Folder` 过滤依据）。
    pub current_cwd: String,
    /// 是否按 `current_cwd` 过滤（ref `session-manager.ts:1904-1906` 的 `filterCwd`）：
    /// 只有**自定义会话目录**才过滤；默认分区目录里列出目录内全部会话
    /// （目录改名后 header 里的旧 cwd 不会让会话消失）。
    pub filter_cwd: bool,
    /// `HOME`（`shorten_path` 用）。
    pub home: String,
    /// 会话**根目录**（`<agentDir>/sessions`）：`All` 作用域要遍历它的每个子目录。
    /// 为空时退回"只用当前分区已有数据"（测试与旧调用点）。
    pub sessions_root: std::path::PathBuf,
    /// 当前目录（`Current Folder`）那一份列表。
    ///
    /// ref `session-selector.ts` 把两个作用域的数据**分开存**：`currentSessions` 与
    /// `allSessions`，切作用域时只是把对应那份交给列表渲染
    /// （`sessionList.setSessions(...)`）。此前 pi-rs 只有一份 `sessions`，
    /// `All` 把全部项目并进来之后再切回 `Current Folder`，那些别的项目的会话**照样在**，
    /// 因为没人把列表换回去（真机反馈）。
    pub current_rows: Vec<SessionRow>,
    /// `All` 作用域那一份列表（渐进扫描往里填，切回当前目录后仍保缓存）。
    pub all_rows: Vec<SessionRow>,
    /// `All` 作用域渐进扫描的接收端（`None` = 没在加载）。
    ///
    /// ref `session-selector.ts:944-970` 的 `allLoad` 控制器 + `onProgress` 回调：
    /// 切到 `All` 后**在后台边扫边发布**，面板每帧轮询这里拿增量。
    pub all_scan: Option<std::sync::mpsc::Receiver<AllScanProgress>>,
    /// `All` 作用域是否正在加载（头部显示 `Loading n/m`，ref `header.ts:142-143`）。
    pub all_loading: bool,
    /// 加载进度 `(loaded, total)`；`None` 表示总数还没算出来（ref 显示 `Loading ...`）。
    pub all_progress: Option<(usize, usize)>,
    /// `All` 作用域的数据是否已加载（切换时惰性加载一次，与 ref 的
    /// `allSessionsLoader` 只在需要时跑一致）。
    pub all_loaded: bool,
    /// `Current Folder` 大目录的后台渐进扫描（小目录仍同步，保持既有首屏/对拍）。
    pub current_scan: Option<std::sync::mpsc::Receiver<AllScanProgress>>,
    /// `Current Folder` 是否正在后台加载。
    pub current_loading: bool,
    /// `Current Folder` 加载进度 `(loaded, total)`。
    pub current_progress: Option<(usize, usize)>,
    /// 选中下标（过滤后列表）。
    pub selected: usize,
    /// 本屏哪些行是**已命名会话**（`lines()` 计算时填充，行号相对返回的行向量）。
    /// 渲染层据此给该行标题上 `warning` 色（golden T67 行 22）。
    pub named_lines: std::cell::RefCell<Vec<usize>>,
}

impl ResumeSelector {
    /// 新建（默认 `Current Folder` 作用域，ref `:716` 的 `scope: "current"`）。
    #[must_use]
    pub fn new() -> Self {
        Self {
            search: String::new(),
            all_scopes: false,
            sort_recent: false,
            show_path: false,
            named_only: false,
            rename: None,
            confirming_delete: false,
            sessions: Vec::new(),
            current_rows: Vec::new(),
            all_rows: Vec::new(),
            current_cwd: String::new(),
            filter_cwd: false,
            home: String::new(),
            sessions_root: std::path::PathBuf::new(),
            all_scan: None,
            all_loading: false,
            all_progress: None,
            all_loaded: false,
            current_scan: None,
            current_loading: false,
            current_progress: None,
            selected: 0,
            named_lines: std::cell::RefCell::new(Vec::new()),
        }
    }

    /// 当前作用域下可见的会话下标（`All` = 全部；`Current Folder` = `cwd` 相同）。
    #[must_use]
    pub fn visible_indices(&self) -> Vec<usize> {
        // ref `session-selector.ts:459-470`：作用域（Current Folder / All）+ `ctrl+n`
        // 的 `Name: Named` 过滤要**叠加**（此前只做了标签、没做过滤）。
        let base: Vec<usize> = self
            .sessions
            .iter()
            .enumerate()
            .filter(|(_, row)| self.all_scopes || !self.filter_cwd || row.cwd == self.current_cwd)
            .filter(|(_, row)| !self.named_only || row.name.is_some())
            .map(|(i, _)| i)
            .collect();
        if self.search.trim().is_empty() {
            return base;
        }
        filter_sessions_by_query(&self.sessions, &base, &self.search, self.sort_recent)
    }

    /// 搜索框追加字符（ref 把未识别的按键交给 `searchInput`）。
    pub fn push_search(&mut self, ch: char) {
        self.search.push(ch);
        self.selected = 0;
    }

    /// 搜索框退格。
    pub fn pop_search(&mut self) -> bool {
        if self.search.pop().is_some() {
            self.selected = 0;
            true
        } else {
            false
        }
    }

    /// 搜索框删掉末尾一个"词"（`ctrl+backspace`，ref `:601-604` 把它转给
    /// `searchInput.handleInput` ⇒ 输入框的删词行为）。
    pub fn pop_search_word(&mut self) -> bool {
        if self.search.pop().is_none() {
            return false;
        }
        while self
            .search
            .chars()
            .last()
            .is_some_and(|ch| !ch.is_whitespace())
        {
            self.search.pop();
        }
        self.selected = 0;
        true
    }

    /// 可见窗口上限（ref `session-selector.ts:311`：`maxVisible = 10`）。
    pub const MAX_VISIBLE: usize = 10;

    /// 可见条数变化后把选中项夹回合法范围（ref `session-selector.ts:394`）。
    pub fn clamp_selection(&mut self) {
        let len = self.visible_indices().len();
        self.selected = self.selected.min(len.saturating_sub(1));
    }

    /// 上移选中项（ref `session-selector.ts:614`：`max(0, selectedIndex - 1)`，**到头夹住**不环绕）。
    pub fn move_up(&mut self) {
        self.selected = self.selected.saturating_sub(1);
    }

    /// 下移选中项（ref `session-selector.ts:618`：`min(len - 1, selectedIndex + 1)`）。
    pub fn move_down(&mut self) {
        let len = self.visible_indices().len();
        if len > 0 {
            self.selected = (self.selected + 1).min(len - 1);
        }
    }

    /// 翻页（ref `:622-626`：`selectedIndex ∓ maxVisible`）。
    pub fn page_up(&mut self, page: usize) {
        self.selected = self.selected.saturating_sub(page.max(1));
    }

    /// 翻页（向下）。
    pub fn page_down(&mut self, page: usize) {
        let len = self.visible_indices().len();
        if len > 0 {
            self.selected = (self.selected + page.max(1)).min(len - 1);
        }
    }

    /// 切换排序模式（`ctrl+s`，ref `app.session.toggleSort`）。
    pub fn toggle_sort(&mut self) {
        self.sort_recent = !self.sort_recent;
        self.clamp_selection();
    }

    /// 进入删除确认态（`ctrl+d`，ref `:543-557`）。
    pub fn enter_delete_confirm(&mut self) {
        self.confirming_delete = true;
    }

    /// 退出删除确认态（Esc / Enter 之后）。
    pub fn exit_delete_confirm(&mut self) {
        self.confirming_delete = false;
    }

    /// 当前选中的会话文件路径（删除用）。
    #[must_use]
    pub fn selected_path(&self) -> Option<std::path::PathBuf> {
        let visible = self.visible_indices();
        let pos = self.selected.min(visible.len().saturating_sub(1));
        visible
            .get(pos)
            .map(|index| self.sessions[*index].path.clone())
    }

    /// 进入重命名模式（`ctrl+r`，ref `session-selector.ts:885-896` 的 `enterRenameMode`）。
    pub fn enter_rename(&mut self) {
        self.rename = Some(String::new());
    }

    /// 退出重命名模式（Esc / 保存后）。
    pub fn exit_rename(&mut self) {
        self.rename = None;
    }

    /// 重命名输入框追加字符。
    pub fn rename_push(&mut self, ch: char) {
        if let Some(text) = self.rename.as_mut() {
            text.push(ch);
        }
    }

    /// 重命名输入框退格。
    pub fn rename_pop(&mut self) {
        if let Some(text) = self.rename.as_mut() {
            text.pop();
        }
    }

    /// 切换"显示完整路径"（`ctrl+p`，ref `app.session.togglePath`）。
    pub fn toggle_path(&mut self) {
        self.show_path = !self.show_path;
    }

    /// 切换"只看命名会话"（`ctrl+n`，ref `app.session.toggleNamedFilter`）。
    pub fn toggle_named(&mut self) {
        self.named_only = !self.named_only;
        self.clamp_selection();
    }

    /// 切换作用域（ref `tui.input.tab`）。
    /// 切换 `Current Folder` / `All`。
    ///
    /// 首次切到 `All` 时**加载全部项目分区**的会话（ref `session-selector.ts:940-1000`
    /// 的 `loadScope("all")`：`All` 有自己的 loader，不是把过滤条件放开而已）。
    pub fn toggle_scope(&mut self) {
        self.all_scopes = !self.all_scopes;
        // **先换列表再决定要不要加载**：ref 的两个作用域各有自己的数据，
        // 切过去显示哪一份、切回来恢复哪一份，都不需要重新扫描。
        self.sessions = if self.all_scopes {
            self.all_rows.clone()
        } else {
            self.current_rows.clone()
        };
        self.selected = 0;
        if self.all_scopes
            && !self.all_loaded
            && self.all_scan.is_none()
            && !self.sessions_root.as_os_str().is_empty()
        {
            // **后台渐进加载**（ref `session-selector.ts:940-1000` 的 `loadScope("all")`）：
            // 之前的做法是同步跑完 `scan_all_sessions` 再塞进面板 —— 会话多时按 Tab
            // 整段卡住、没有任何反馈，用户看到的是"顿一下然后一次性出现"。
            // 现在起一个后台线程边扫边发布，面板每帧轮询 `poll_all_scan`。
            let (tx, rx) = std::sync::mpsc::channel();
            let root = self.sessions_root.clone();
            std::thread::spawn(move || scan_all_sessions_progressive(&root, &tx));
            self.all_scan = Some(rx);
            self.all_loading = true;
            self.all_progress = None;
        }
        self.clamp_selection();
    }

    /// 设置 `Current Folder` 那份列表（打开面板、删除/重命名后重扫时调用）。
    ///
    /// 当前作用域是 `Current Folder` 时同步换掉显示列表；是 `All` 时只更新缓存。
    pub fn set_current_rows(&mut self, rows: Vec<SessionRow>) {
        self.current_rows = rows;
        if !self.all_scopes {
            self.sessions = self.current_rows.clone();
            self.clamp_selection();
        }
    }

    /// 打开 `/resume` 时载入当前目录：**小目录同步扫描**（行为与既有对拍一致），
    /// 大目录起后台线程渐进发布，面板立即显示而不阻塞 UI 线程。
    pub fn start_current_scan(&mut self, dir: &std::path::Path) {
        self.current_scan = None;
        self.current_loading = false;
        self.current_progress = None;
        let mut total_bytes = 0u64;
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) == Some("jsonl") {
                    total_bytes += std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
                }
            }
        }
        // 8 MiB 以内同步：测试夹具与小目录保持既有首屏即时出结果的语义。
        if total_bytes <= 8 * 1024 * 1024 {
            self.set_current_rows(scan_sessions(dir));
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let root = dir.to_path_buf();
        std::thread::spawn(move || scan_current_progressive(&root, &tx));
        self.current_scan = Some(rx);
        self.current_loading = true;
    }

    /// 轮询当前目录后台扫描（与 `poll_all_scan` 同节奏）。
    pub fn poll_current_scan(&mut self) -> bool {
        let Some(rx) = self.current_scan.take() else {
            return false;
        };
        let mut changed = false;
        loop {
            match rx.try_recv() {
                Ok(AllScanProgress::Partial(rows, loaded, total)) => {
                    self.current_rows = rows;
                    self.current_progress = Some((loaded, total));
                    if !self.all_scopes {
                        self.sessions = self.current_rows.clone();
                        self.clamp_selection();
                        changed = true;
                    }
                }
                Ok(AllScanProgress::Done(rows)) => {
                    self.current_rows = rows;
                    self.current_loading = false;
                    self.current_progress = None;
                    self.current_scan = None;
                    if !self.all_scopes {
                        self.sessions = self.current_rows.clone();
                        self.clamp_selection();
                        changed = true;
                    }
                    return changed;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    self.current_scan = Some(rx);
                    return changed;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.current_loading = false;
                    self.current_progress = None;
                    self.current_scan = None;
                    return true;
                }
            }
        }
    }

    /// 会话被增删改后失效 `All` 缓存（ref `refreshSessionsAfterMutation()` 会重载
    /// 当前作用域；`All` 那份下次切过去时重扫，避免列出已删除的会话）。
    pub fn invalidate_all_cache(&mut self) {
        self.all_rows.clear();
        self.all_loaded = false;
        self.all_scan = None;
        self.all_loading = false;
        self.all_progress = None;
    }

    /// 轮询后台扫描的增量（每次 TUI 帧调用一次）。
    ///
    /// 返回 `true` 表示面板内容变了、需要重绘。行为对齐 ref `onProgress`：
    /// 每条 `Partial` 都是**整份快照**（已扫到的全部行），拿到就替换并刷新进度。
    pub fn poll_all_scan(&mut self) -> bool {
        let Some(rx) = self.all_scan.take() else {
            return false;
        };
        let mut changed = false;
        loop {
            match rx.try_recv() {
                Ok(AllScanProgress::Partial(rows, loaded, total)) => {
                    // 合并当前分区已有行：`scan_all_sessions` 覆盖 sessions_root 下的分区，
                    // 而 `Current Folder` 可能来自自定义会话目录（不在 root 内）。
                    self.all_rows = rows;
                    self.all_progress = Some((loaded, total));
                    // 只有在 `All` 作用域下才影响显示；切回当前目录期间扫描继续跑，
                    // 结果留在缓存里（ref 的 `allLoad` 同样不因切作用域而取消）。
                    if self.all_scopes {
                        self.sessions = self.all_rows.clone();
                        self.clamp_selection();
                        changed = true;
                    }
                }
                Ok(AllScanProgress::Done(rows)) => {
                    self.all_rows = rows;
                    self.all_loaded = true;
                    self.all_loading = false;
                    self.all_progress = None;
                    self.all_scan = None;
                    if self.all_scopes {
                        self.sessions = self.all_rows.clone();
                        self.clamp_selection();
                        changed = true;
                    }
                    return changed;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    // 还没扫完：把接收端放回去，下一帧继续。
                    self.all_scan = Some(rx);
                    return changed;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    // 扫描线程意外退出：收尾，避免永远停在 Loading。
                    self.all_loaded = true;
                    self.all_loading = false;
                    self.all_progress = None;
                    self.all_scan = None;
                    return true;
                }
            }
        }
    }

    /// 头部是否显示 `Loading n/m`（ref `header.ts:142-143`）。
    #[must_use]
    pub fn loading_text(&self) -> Option<String> {
        let (loading, progress) = if self.all_scopes {
            (self.all_loading, self.all_progress)
        } else {
            (self.current_loading, self.current_progress)
        };
        if !loading {
            return None;
        }
        Some(match progress {
            Some((loaded, total)) => format!("Loading {loaded}/{total}"),
            None => "Loading ...".to_string(),
        })
    }

    /// 面板行（**不含**上下边框；边框由 `render_all` 画）。
    #[must_use]
    pub fn lines(&self, width: usize) -> Vec<String> {
        if let Some(text) = self.rename.as_ref() {
            // ref `:885-900`：重命名模式**整块替换**成 `Rename Session` 面板。
            return vec![
                String::new(),
                " Rename Session".to_string(),
                String::new(),
                if text.is_empty() {
                    ">".to_string()
                } else {
                    format!("> {text}")
                },
                String::new(),
                " enter to save · escape/ctrl+c to cancel".to_string(),
                String::new(),
            ];
        }
        let title = if self.all_scopes {
            // golden 实测（T37）：All 作用域标题是 `Resume Session (All)`，不是 `(All Folders)`。
            "Resume Session (All)"
        } else {
            "Resume Session (Current Folder)"
        };
        // 右状态：作用域单选 + 名称过滤 + 排序（ref `:136-150`）。
        // 加载中时作用域段换成 `Loading n/m`（ref `:142-143`），Name/Sort 照常显示。
        let scope = if let Some(progress) = self.loading_text() {
            format!("○ Current Folder | {progress}")
        } else if self.all_scopes {
            "○ Current Folder | ◉ All".to_string()
        } else {
            "◉ Current Folder | ○ All".to_string()
        };
        let sort = if self.sort_recent {
            "Recent"
        } else {
            "Threaded"
        };
        let name = if self.named_only { "Named" } else { "All" };
        let right = format!("{scope}  Name: {name}  Sort: {sort}");
        let left_width = pi_tui::display_width(title);
        let right_width = pi_tui::display_width(&right);
        let spacing = width.saturating_sub(left_width + right_width);
        let header =
            pi_tui::clamp_to_width(&format!("{title}{}{right}", " ".repeat(spacing)), width);
        let mut lines = vec![
            String::new(),
            header,
            if self.confirming_delete {
                // ref `:158-161`：确认态把第 1 行提示换成红色确认文案，第 2 行留空。
                "Delete session? enter confirm · escape/ctrl+c cancel".to_string()
            } else {
                "tab scope · re:<pattern> regex · \"phrase\" exact".to_string()
            },
            if self.confirming_delete {
                String::new()
            } else {
                format!(
                    "ctrl+s sort · ctrl+n named · ctrl+d delete · ctrl+p path ({}) · ctrl+r rename",
                    if self.show_path { "on" } else { "off" }
                )
            },
            String::new(),
        ];
        lines.push(">".to_string());
        lines.push(String::new());
        self.named_lines.borrow_mut().clear();
        let visible = self.visible_indices();
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis());
        if visible.is_empty() {
            if self.all_scopes {
                // golden 实测（T37）：无会话时文案是 `  No sessions found`（**无句号**）。
                lines.push("  No sessions found".to_string());
            } else if self.named_only {
                // T54 golden：开了 `ctrl+n` 之后空态文案不同。
                lines.push(
                    "  No named sessions in current folder. Press ctrl+n to show all, or Tab to view all."
                        .to_string(),
                );
            } else {
                lines.push("  No sessions in current folder. Press Tab to view all.".to_string());
            }
        } else {
            // ref `session-selector.ts:450-454`：可见窗口 10 条，选中项尽量居中
            // （`max(0, min(selected - maxVisible/2, total - maxVisible))`）。
            let selected = self.selected.min(visible.len().saturating_sub(1));
            let (start, end) = pi_tui::selector_window(visible.len(), selected, Self::MAX_VISIBLE);
            for (pos, index) in visible.iter().enumerate() {
                if pos < start || pos >= end {
                    continue;
                }
                let row = &self.sessions[*index];
                let cursor = if pos == selected { "› " } else { "  " };
                // ref `:468-470`：有名字显示名字，否则显示首条消息。
                // ref `session-selector.ts:469-471`：名字优先，其次首条消息；
                // 两种来源都做"控制字符 → 空格 + trim"（多行首消息否则会把换行带进列表行）。
                let summary = row
                    .name
                    .clone()
                    .or_else(|| row.summary.clone())
                    .unwrap_or_else(|| "(no messages)".to_string())
                    .chars()
                    .map(|ch| if ch.is_control() { ' ' } else { ch })
                    .collect::<String>()
                    .trim()
                    .to_string();
                let age = format_session_age(now_ms, row.modified_ms);
                let mut right = format!("{} {age}", row.message_count);
                if self.all_scopes && !row.cwd.is_empty() {
                    right = format!("{} {right}", shorten_path(&row.cwd, &self.home));
                }
                let left_width = pi_tui::display_width(cursor) + pi_tui::display_width(&summary);
                let right_width = pi_tui::display_width(&right);
                let spacing = width.saturating_sub(left_width + right_width).max(1);
                if row.name.is_some() {
                    self.named_lines.borrow_mut().push(lines.len());
                }
                lines.push(pi_tui::clamp_to_width(
                    &format!("{cursor}{summary}{}{right}", " ".repeat(spacing)),
                    width,
                ));
            }
            // ref `:519-525`：**仅当**窗口被裁剪（`start > 0 || end < total`）才追加
            // `  (n/total)`；不裁剪时不加，保证单会话/少量会话的面板与旧 golden 一致。
            if start > 0 || end < visible.len() {
                lines.push(pi_tui::selector_scroll_hint(selected, visible.len()));
            }
        }
        lines.push(String::new());
        lines
    }
}

impl ResumeSelector {
    /// 本屏已命名会话的行号（相对 `lines()` 的返回值）。
    #[must_use]
    pub fn named_lines(&self) -> Vec<usize> {
        self.named_lines.borrow().clone()
    }
}

impl Default for ResumeSelector {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod resume_tests {
    use super::ResumeSelector;

    /// T36 golden：会话选择器首屏（含头部两行提示、`>`、空态文案）逐字节对齐。
    #[test]
    fn lines_match_t36_first_screen() {
        let lines = ResumeSelector::new().lines(100);
        let expected = [
            "",
            "Resume Session (Current Folder)                  ◉ Current Folder | ○ All  Name: All  Sort: Threa",
            "tab scope · re:<pattern> regex · \"phrase\" exact",
            "ctrl+s sort · ctrl+n named · ctrl+d delete · ctrl+p path (off) · ctrl+r rename",
            "",
            ">",
            "",
            "  No sessions in current folder. Press Tab to view all.",
            "",
        ];
        assert_eq!(lines.len(), expected.len(), "{lines:#?}");
        // 头部被宽度截断（golden 行 12 在 100 列处截断）⇒ 逐字符前缀比较
        assert_eq!(
            lines[1].chars().count(),
            100,
            "头部应截断到 100 列：{:?}",
            lines[1]
        );
        assert!(lines[1].starts_with("Resume Session (Current Folder)"));
        assert_eq!(&lines[2..], &expected[2..]);
    }

    /// 作用域切换（`Tab`）：标题与单选状态同步变化。
    #[test]
    fn scope_toggle_updates_title_and_radios() {
        let mut selector = ResumeSelector::new();
        selector.toggle_scope();
        let lines = selector.lines(120);
        assert!(
            lines[1].starts_with("Resume Session (All)"),
            "{:?}",
            lines[1]
        );
        assert!(
            lines[1].contains("○ Current Folder | ◉ All"),
            "{:?}",
            lines[1]
        );
    }
}

/// 扫描**所有项目分区**下的会话（`/resume` 的 `All` 作用域）。
///
/// ref `session-manager.ts:1935-1960` 的 `listAll`：遍历 `<sessionsDir>` 下
/// 每个子目录（每个项目一个），把各自 `*.jsonl` 收进来。
///
/// 此前 `/resume` 只对**当前分区**跑 `scan_sessions`，`All` 仅放开了过滤条件，
/// 数据还是那一份 ⇒ 按 Tab 切到 `All` 看不到别的项目下的会话。
/// `/resume` 扫描并发上限（ref `MAX_CONCURRENT_METADATA_LOADS = 10`）。
const MAX_RESUME_SCAN_WORKERS: usize = 10;

fn sort_session_rows(rows: &mut [SessionRow]) {
    rows.sort_by(|a, b| {
        b.modified_ms
            .cmp(&a.modified_ms)
            .then_with(|| a.path.cmp(&b.path))
    });
}

fn collect_dir_jsonl(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) == Some("jsonl") {
            out.push(path);
        }
    }
}

fn collect_all_candidates(sessions_dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut candidates = Vec::new();
    let Ok(entries) = std::fs::read_dir(sessions_dir) else {
        return candidates;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_dir_jsonl(&path, &mut candidates);
        } else if path.extension().and_then(|e| e.to_str()) == Some("jsonl") {
            candidates.push(path);
        }
    }
    candidates
}

fn sort_candidates_by_mtime(paths: &mut [std::path::PathBuf]) {
    let mtime = |path: &std::path::Path| -> u128 {
        std::fs::metadata(path)
            .ok()
            .and_then(|meta| meta.modified().ok())
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |since| since.as_millis())
    };
    paths.sort_by(|a, b| mtime(b).cmp(&mtime(a)).then_with(|| a.cmp(b)));
}

/// 并发扫描候选会话文件；`on_progress(loaded, total, rows)` 返回 `false` 时停止取新任务。
fn scan_paths_with_progress<F>(paths: &[std::path::PathBuf], mut on_progress: F) -> Vec<SessionRow>
where
    F: FnMut(usize, usize, &[SessionRow]) -> bool,
{
    let total = paths.len();
    if total == 0 {
        return Vec::new();
    }
    let next = std::sync::atomic::AtomicUsize::new(0);
    let cancelled = std::sync::atomic::AtomicBool::new(false);
    let (result_tx, result_rx) = std::sync::mpsc::channel::<Option<SessionRow>>();
    let workers = total.min(MAX_RESUME_SCAN_WORKERS);
    std::thread::scope(|scope| {
        for _ in 0..workers {
            let result_tx = result_tx.clone();
            let next = &next;
            let cancelled = &cancelled;
            scope.spawn(move || loop {
                if cancelled.load(std::sync::atomic::Ordering::Relaxed) {
                    break;
                }
                let index = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let Some(path) = paths.get(index) else {
                    break;
                };
                let row = scan_session_file(path);
                if result_tx.send(row).is_err() {
                    cancelled.store(true, std::sync::atomic::Ordering::Relaxed);
                    break;
                }
            });
        }
        drop(result_tx);
        let mut rows = Vec::with_capacity(total);
        let mut loaded = 0usize;
        let mut keep_going = true;
        while let Ok(result) = result_rx.recv() {
            if let Some(row) = result {
                rows.push(row);
            }
            loaded += 1;
            if keep_going {
                keep_going = on_progress(loaded, total, &rows);
                if !keep_going {
                    cancelled.store(true, std::sync::atomic::Ordering::Relaxed);
                }
            }
        }
        rows
    })
}

/// 扫描**所有项目分区**下的会话（`/resume` 的 `All` 作用域）。
///
/// ref `session-manager.ts:1935-1960` 的 `listAll`：遍历 `<sessionsDir>` 下
/// 每个子目录（每个项目一个），把各自 `*.jsonl` 收进来。
pub fn scan_all_sessions(sessions_dir: &std::path::Path) -> Vec<SessionRow> {
    let candidates = collect_all_candidates(sessions_dir);
    let mut rows = scan_paths_with_progress(&candidates, |_, _, _| true);
    sort_session_rows(&mut rows);
    rows
}

/// `All` 作用域渐进扫描的进度消息（ref `session-manager.ts:1990-2002`
/// 的 `progress(loaded, total, partialSessions)`）。
pub enum AllScanProgress {
    /// 已加载 `loaded`/`total`，附带**当前已加载的全部行**（ref 每次发布都是整份快照）。
    Partial(Vec<SessionRow>, usize, usize),
    /// 扫完了。
    Done(Vec<SessionRow>),
}

/// ref `session-manager.ts:894`：每扫 100 个文件发布一次（另加首个与最后一个）。
const ALL_SESSION_PUBLISH_INTERVAL: usize = 100;

/// 渐进扫描全部分区，边扫边通过 `tx` 发布（ref `SessionManager.listAll(onProgress)`）。
///
/// 与 [`scan_all_sessions`] 的行集合完全相同，区别只在**发布节奏**；并发扫描上限 10。
pub fn scan_all_sessions_progressive(
    sessions_dir: &std::path::Path,
    tx: &std::sync::mpsc::Sender<AllScanProgress>,
) {
    let mut candidates = collect_all_candidates(sessions_dir);
    let total = candidates.len();
    if total == 0 {
        let _ = tx.send(AllScanProgress::Done(Vec::new()));
        return;
    }
    sort_candidates_by_mtime(&mut candidates);
    let rows = scan_paths_with_progress(&candidates, |loaded, total, rows| {
        let publish =
            loaded == 1 || loaded.is_multiple_of(ALL_SESSION_PUBLISH_INTERVAL) || loaded == total;
        if !publish {
            return true;
        }
        let mut snapshot = rows.to_vec();
        sort_session_rows(&mut snapshot);
        tx.send(AllScanProgress::Partial(snapshot, loaded, total))
            .is_ok()
    });
    let mut snapshot = rows;
    sort_session_rows(&mut snapshot);
    let _ = tx.send(AllScanProgress::Done(snapshot));
}

/// 单目录后台渐进扫描：与 `scan_sessions` 行集合与排序一致，边扫边发布快照。
fn scan_current_progressive(dir: &std::path::Path, tx: &std::sync::mpsc::Sender<AllScanProgress>) {
    let mut candidates = Vec::new();
    collect_dir_jsonl(dir, &mut candidates);
    let total = candidates.len();
    if total == 0 {
        let _ = tx.send(AllScanProgress::Done(Vec::new()));
        return;
    }
    sort_candidates_by_mtime(&mut candidates);
    let rows = scan_paths_with_progress(&candidates, |loaded, total, rows| {
        let publish = loaded == 1 || loaded.is_multiple_of(10) || loaded == total;
        if !publish {
            return true;
        }
        let mut snapshot = rows.to_vec();
        sort_session_rows(&mut snapshot);
        tx.send(AllScanProgress::Partial(snapshot, loaded, total))
            .is_ok()
    });
    let mut snapshot = rows;
    sort_session_rows(&mut snapshot);
    let _ = tx.send(AllScanProgress::Done(snapshot));
}

pub fn scan_sessions(dir: &std::path::Path) -> Vec<SessionRow> {
    let mut candidates = Vec::new();
    collect_dir_jsonl(dir, &mut candidates);
    let mut rows = scan_paths_with_progress(&candidates, |_, _, _| true);
    sort_session_rows(&mut rows);
    rows
}

/// 解析单个会话文件（`/resume` 列表用）。
///
/// 返回 `None` 表示这个文件不算会话：读不出来，或第一行不是 `session` 头
/// （ref `session-manager.ts:809-813`）。
#[derive(serde::Deserialize)]
struct ScanBlock {
    #[serde(rename = "type")]
    kind: Option<String>,
    text: Option<String>,
}

enum ScanContent {
    Text(String),
    Blocks(Vec<String>),
}

impl<'de> serde::Deserialize<'de> for ScanContent {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct ContentVisitor;
        impl<'de> serde::de::Visitor<'de> for ContentVisitor {
            type Value = ScanContent;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("string, array or null")
            }

            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                Ok(ScanContent::Text(value.to_string()))
            }

            fn visit_string<E>(self, value: String) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                Ok(ScanContent::Text(value))
            }

            fn visit_unit<E>(self) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                Ok(ScanContent::Blocks(Vec::new()))
            }

            fn visit_bool<E>(self, _value: bool) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                Ok(ScanContent::Blocks(Vec::new()))
            }

            fn visit_i64<E>(self, _value: i64) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                Ok(ScanContent::Blocks(Vec::new()))
            }

            fn visit_u64<E>(self, _value: u64) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                Ok(ScanContent::Blocks(Vec::new()))
            }

            fn visit_f64<E>(self, _value: f64) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                Ok(ScanContent::Blocks(Vec::new()))
            }

            fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
            where
                A: serde::de::SeqAccess<'de>,
            {
                let mut parts = Vec::new();
                while let Some(block) = seq.next_element::<ScanBlock>()? {
                    if block.kind.as_deref() == Some("text") {
                        if let Some(text) = block.text {
                            parts.push(text);
                        }
                    }
                }
                Ok(ScanContent::Blocks(parts))
            }
        }
        deserializer.deserialize_any(ContentVisitor)
    }
}

#[derive(serde::Deserialize)]
struct ScanMessage {
    role: Option<String>,
    content: Option<ScanContent>,
}

impl ScanMessage {
    fn text(&self) -> Option<String> {
        let text = match self.content.as_ref()? {
            ScanContent::Text(text) => text.clone(),
            ScanContent::Blocks(parts) => {
                if parts.is_empty() {
                    return None;
                }
                parts.join(" ")
            }
        };
        Some(text.trim().to_string())
    }
}

/// 轻量 JSON 字段扫描器（`/resume` 与 `/tree` 共用的行内快路径）。
///
/// 只解析顶层少量字符串、`message.role` 和 `message.content` 的原始字节区间；
/// `toolResult`/`system` 等不需要正文的消息不构造完整 DOM，也不分配超大 `content`。
/// 任何非标准结构或解析失败都返回 `None`，由调用方回退到 `serde_json` 通用解析。
struct FastJson<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> FastJson<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len()
            && matches!(self.bytes[self.pos], b' ' | b'\t' | b'\n' | b'\r')
        {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn take(&mut self, byte: u8) -> Option<()> {
        if self.peek() == Some(byte) {
            self.pos += 1;
            Some(())
        } else {
            None
        }
    }

    fn hex4(&mut self) -> Option<u16> {
        let text = self.bytes.get(self.pos..self.pos + 4)?;
        let text = std::str::from_utf8(text).ok()?;
        let value = u16::from_str_radix(text, 16).ok()?;
        self.pos += 4;
        Some(value)
    }

    /// 扫过 JSON 字符串并只验证语法（不分配、不解码）。
    fn skip_string(&mut self) -> Option<()> {
        let bytes = self.bytes;
        if bytes.get(self.pos) != Some(&b'"') {
            return None;
        }
        let mut index = self.pos + 1;
        loop {
            while index < bytes.len() {
                let byte = bytes[index];
                if byte == b'"' {
                    self.pos = index + 1;
                    return Some(());
                }
                if byte == b'\\' || byte < 0x20 {
                    break;
                }
                index += 1;
            }
            let byte = *bytes.get(index)?;
            if byte == b'"' {
                self.pos = index + 1;
                return Some(());
            }
            if byte < 0x20 {
                return None;
            }
            // `\` 转义
            index += 1;
            let escape = *bytes.get(index)?;
            match escape {
                b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't' => index += 1,
                b'u' => {
                    index += 1;
                    self.pos = index;
                    let code = self.hex4()?;
                    index = self.pos;
                    if (0xD800..=0xDBFF).contains(&code) {
                        if bytes.get(index..index + 2)? != b"\\u" {
                            return None;
                        }
                        index += 2;
                        self.pos = index;
                        let low = self.hex4()?;
                        index = self.pos;
                        if !(0xDC00..=0xDFFF).contains(&low) {
                            return None;
                        }
                    } else if (0xDC00..=0xDFFF).contains(&code) {
                        return None;
                    }
                }
                _other => return None,
            }
        }
    }

    fn parse_string_range(&mut self) -> Option<(usize, usize)> {
        let start = self.pos;
        self.skip_string()?;
        Some((start, self.pos))
    }

    fn parse_string(&mut self) -> Option<String> {
        let range = self.parse_string_range()?;
        let inner = self.bytes.get(range.0 + 1..range.1 - 1)?;
        if !inner.contains(&b'\\') {
            return std::str::from_utf8(inner).ok().map(str::to_string);
        }
        serde_json::from_slice::<String>(self.bytes.get(range.0..range.1)?).ok()
    }

    fn parse_key(&mut self) -> Option<std::borrow::Cow<'a, str>> {
        let range = self.parse_string_range()?;
        let inner = self.bytes.get(range.0 + 1..range.1 - 1)?;
        if !inner.contains(&b'\\') {
            return std::str::from_utf8(inner)
                .ok()
                .map(std::borrow::Cow::Borrowed);
        }
        serde_json::from_slice::<String>(self.bytes.get(range.0..range.1)?)
            .ok()
            .map(std::borrow::Cow::Owned)
    }

    fn parse_nullable_string(&mut self) -> Option<Option<String>> {
        self.skip_ws();
        if self.bytes[self.pos..].starts_with(b"null") {
            self.pos += 4;
            Some(None)
        } else {
            self.parse_string().map(Some)
        }
    }

    fn skip_number(&mut self) -> Option<()> {
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek()? {
            b'0' => self.pos += 1,
            byte if (b'1'..=b'9').contains(&byte) => {
                self.pos += 1;
                while self.peek().is_some_and(|byte| byte.is_ascii_digit()) {
                    self.pos += 1;
                }
            }
            _other => return None,
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            if !self.peek().is_some_and(|byte| byte.is_ascii_digit()) {
                return None;
            }
            while self.peek().is_some_and(|byte| byte.is_ascii_digit()) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if !self.peek().is_some_and(|byte| byte.is_ascii_digit()) {
                return None;
            }
            while self.peek().is_some_and(|byte| byte.is_ascii_digit()) {
                self.pos += 1;
            }
        }
        Some(())
    }

    fn skip_literal(&mut self, literal: &[u8]) -> Option<()> {
        if self.bytes[self.pos..].starts_with(literal) {
            self.pos += literal.len();
            Some(())
        } else {
            None
        }
    }

    fn skip_value(&mut self, depth: usize) -> Option<()> {
        if depth > 128 {
            return None;
        }
        self.skip_ws();
        match self.peek()? {
            b'"' => self.skip_string(),
            b'{' => {
                self.pos += 1;
                self.skip_ws();
                if self.take(b'}').is_some() {
                    return Some(());
                }
                loop {
                    self.skip_ws();
                    self.skip_string()?;
                    self.skip_ws();
                    self.take(b':')?;
                    self.skip_value(depth + 1)?;
                    self.skip_ws();
                    match self.peek()? {
                        b',' => self.pos += 1,
                        b'}' => {
                            self.pos += 1;
                            return Some(());
                        }
                        _other => return None,
                    }
                }
            }
            b'[' => {
                self.pos += 1;
                self.skip_ws();
                if self.take(b']').is_some() {
                    return Some(());
                }
                loop {
                    self.skip_value(depth + 1)?;
                    self.skip_ws();
                    match self.peek()? {
                        b',' => self.pos += 1,
                        b']' => {
                            self.pos += 1;
                            return Some(());
                        }
                        _other => return None,
                    }
                }
            }
            b't' => self.skip_literal(b"true"),
            b'f' => self.skip_literal(b"false"),
            b'n' => self.skip_literal(b"null"),
            b'-' | b'0'..=b'9' => self.skip_number(),
            _other => None,
        }
    }

    fn finish(&mut self) -> Option<()> {
        self.skip_ws();
        (self.pos == self.bytes.len()).then_some(())
    }
}

struct RawScanMessage {
    role: Option<String>,
    content: Option<(usize, usize)>,
}

struct RawScanLine {
    kind: Option<String>,
    cwd: Option<String>,
    id: Option<String>,
    parent_id: Option<String>,
    timestamp: Option<String>,
    name: Option<String>,
    target_id: Option<String>,
    label: Option<String>,
    message_present: bool,
    message: Option<RawScanMessage>,
}

fn scan_message_object(scanner: &mut FastJson<'_>) -> Option<RawScanMessage> {
    scanner.skip_ws();
    scanner.take(b'{')?;
    let mut role: Option<String> = None;
    let mut content: Option<(usize, usize)> = None;
    let mut seen = 0u8;
    scanner.skip_ws();
    if scanner.take(b'}').is_some() {
        return Some(RawScanMessage { role, content });
    }
    loop {
        scanner.skip_ws();
        let key = scanner.parse_key()?;
        scanner.skip_ws();
        scanner.take(b':')?;
        match key.as_ref() {
            "role" => {
                if seen & 1 != 0 {
                    return None;
                }
                seen |= 1;
                role = scanner.parse_nullable_string()?;
            }
            "content" => {
                if seen & 2 != 0 {
                    return None;
                }
                seen |= 2;
                scanner.skip_ws();
                let start = scanner.pos;
                scanner.skip_value(1)?;
                content = Some((start, scanner.pos));
            }
            _other => scanner.skip_value(1)?,
        }
        scanner.skip_ws();
        match scanner.peek()? {
            b',' => scanner.pos += 1,
            b'}' => {
                scanner.pos += 1;
                return Some(RawScanMessage { role, content });
            }
            _other => return None,
        }
    }
}

fn parse_raw_scan_line(bytes: &[u8]) -> Option<RawScanLine> {
    // 非法 UTF-8 是损坏 JSON 行；直接回退到 serde（它会把该行判为坏行跳过）。
    let _ = std::str::from_utf8(bytes).ok()?;
    let mut scanner = FastJson::new(bytes);
    scanner.skip_ws();
    scanner.take(b'{')?;
    let mut kind = None;
    let mut cwd = None;
    let mut id = None;
    let mut parent_id = None;
    let mut timestamp = None;
    let mut name = None;
    let mut target_id = None;
    let mut label = None;
    let mut message_present = false;
    let mut message = None;
    let mut seen = 0u16;
    scanner.skip_ws();
    if scanner.take(b'}').is_some() {
        scanner.finish()?;
        return Some(RawScanLine {
            kind,
            cwd,
            id,
            parent_id,
            timestamp,
            name,
            target_id,
            label,
            message_present,
            message,
        });
    }
    loop {
        scanner.skip_ws();
        let key = scanner.parse_key()?;
        scanner.skip_ws();
        scanner.take(b':')?;
        let bit = match key.as_ref() {
            "type" => 1,
            "cwd" => 2,
            "id" => 4,
            "parentId" => 8,
            "timestamp" => 16,
            "name" => 32,
            "targetId" => 64,
            "label" => 128,
            "message" => 256,
            _other => 0,
        };
        if bit != 0 {
            if seen & bit != 0 {
                return None;
            }
            seen |= bit;
        }
        match key.as_ref() {
            "type" => kind = scanner.parse_nullable_string()?,
            "cwd" => cwd = scanner.parse_nullable_string()?,
            "id" => id = scanner.parse_nullable_string()?,
            "parentId" => parent_id = scanner.parse_nullable_string()?,
            "timestamp" => timestamp = scanner.parse_nullable_string()?,
            "name" => name = scanner.parse_nullable_string()?,
            "targetId" => target_id = scanner.parse_nullable_string()?,
            "label" => label = scanner.parse_nullable_string()?,
            "message" => {
                scanner.skip_ws();
                message_present = true;
                if scanner.bytes[scanner.pos..].starts_with(b"null") {
                    scanner.pos += 4;
                    message = None;
                } else if scanner.peek() == Some(b'{') {
                    message = Some(scan_message_object(&mut scanner)?);
                } else {
                    return None;
                }
            }
            _other => scanner.skip_value(1)?,
        }
        scanner.skip_ws();
        match scanner.peek()? {
            b',' => scanner.pos += 1,
            b'}' => {
                scanner.pos += 1;
                break;
            }
            _other => return None,
        }
    }
    scanner.finish()?;
    Some(RawScanLine {
        kind,
        cwd,
        id,
        parent_id,
        timestamp,
        name,
        target_id,
        label,
        message_present,
        message,
    })
}

/// 从 `content` 原始字节区间提取 `/resume` 需要的完整文本（与 `ScanContent` 同口径）。
fn extract_resume_content(bytes: &[u8], range: (usize, usize)) -> Option<String> {
    let content = bytes.get(range.0..range.1)?;
    let mut scanner = FastJson::new(content);
    scanner.skip_ws();
    match scanner.peek() {
        Some(b'"') => {
            let text = scanner.parse_string()?;
            scanner.finish()?;
            Some(text.trim().to_string())
        }
        Some(b'[') => {
            let mut parts: Vec<String> = Vec::new();
            scanner.pos += 1;
            scanner.skip_ws();
            if scanner.take(b']').is_some() {
                return Some(String::new());
            }
            loop {
                scanner.skip_ws();
                scanner.take(b'{')?;
                let mut block_kind: Option<String> = None;
                let mut block_text: Option<String> = None;
                let mut seen = 0u8;
                scanner.skip_ws();
                if scanner.take(b'}').is_none() {
                    loop {
                        scanner.skip_ws();
                        let key = scanner.parse_key()?;
                        scanner.skip_ws();
                        scanner.take(b':')?;
                        match key.as_ref() {
                            "type" => {
                                if seen & 1 != 0 {
                                    return None;
                                }
                                seen |= 1;
                                block_kind = scanner.parse_nullable_string()?;
                            }
                            "text" => {
                                if seen & 2 != 0 {
                                    return None;
                                }
                                seen |= 2;
                                block_text = scanner.parse_nullable_string()?;
                            }
                            _other => scanner.skip_value(1)?,
                        }
                        scanner.skip_ws();
                        match scanner.peek()? {
                            b',' => scanner.pos += 1,
                            b'}' => {
                                scanner.pos += 1;
                                break;
                            }
                            _other => return None,
                        }
                    }
                }
                if block_kind.as_deref() == Some("text") {
                    if let Some(text) = block_text {
                        parts.push(text);
                    }
                }
                scanner.skip_ws();
                match scanner.peek()? {
                    b',' => scanner.pos += 1,
                    b']' => {
                        scanner.pos += 1;
                        break;
                    }
                    _other => return None,
                }
            }
            scanner.finish()?;
            Some(parts.join(" ").trim().to_string())
        }
        Some(b'{') => None,
        Some(_other) => {
            scanner.skip_value(0)?;
            scanner.finish()?;
            Some(String::new())
        }
        None => Some(String::new()),
    }
}

fn first_line_trimmed(text: &str) -> String {
    text.split('\n')
        .next()
        .unwrap_or_default()
        .trim()
        .to_string()
}

/// 从 `content` 原始字节区间提取 `/tree` 首行摘要（与 `tree_rows_from_session` 的 `text_of` 同口径）。
fn extract_tree_content(bytes: &[u8], range: (usize, usize)) -> Option<String> {
    let content = bytes.get(range.0..range.1)?;
    let mut scanner = FastJson::new(content);
    scanner.skip_ws();
    match scanner.peek() {
        Some(b'"') => {
            let text = scanner.parse_string()?;
            Some(first_line_trimmed(&text))
        }
        Some(b'[') => {
            scanner.pos += 1;
            scanner.skip_ws();
            if scanner.take(b']').is_some() {
                return Some(String::new());
            }
            loop {
                scanner.skip_ws();
                if scanner.peek() != Some(b'{') {
                    return Some(String::new());
                }
                scanner.pos += 1;
                let mut block_kind: Option<String> = None;
                let mut block_text: Option<String> = None;
                scanner.skip_ws();
                if scanner.take(b'}').is_none() {
                    loop {
                        scanner.skip_ws();
                        let key = scanner.parse_key()?;
                        scanner.skip_ws();
                        scanner.take(b':')?;
                        scanner.skip_ws();
                        match key.as_ref() {
                            "type" => {
                                if scanner.peek() == Some(b'"') {
                                    block_kind = scanner.parse_string();
                                } else {
                                    scanner.skip_value(1)?;
                                }
                            }
                            "text" => {
                                if scanner.peek() == Some(b'"') {
                                    block_text = scanner.parse_string();
                                } else {
                                    scanner.skip_value(1)?;
                                }
                            }
                            _other => scanner.skip_value(1)?,
                        }
                        scanner.skip_ws();
                        match scanner.peek()? {
                            b',' => scanner.pos += 1,
                            b'}' => {
                                scanner.pos += 1;
                                break;
                            }
                            _other => return None,
                        }
                    }
                }
                if block_kind.as_deref() == Some("text") {
                    if let Some(text) = block_text {
                        return Some(first_line_trimmed(&text));
                    }
                }
                scanner.skip_ws();
                match scanner.peek()? {
                    b',' => scanner.pos += 1,
                    b']' => return Some(String::new()),
                    _other => return None,
                }
            }
        }
        Some(_other) => Some(String::new()),
        None => Some(String::new()),
    }
}

/// `/resume` 列表扫描用的一行（慢速回退路径；快路径见 `FastJson`）。
#[derive(serde::Deserialize)]
struct ScanLine {
    #[serde(rename = "type")]
    kind: Option<String>,
    cwd: Option<String>,
    id: Option<String>,
    timestamp: Option<String>,
    name: Option<String>,
    message: Option<ScanMessage>,
}

struct ScanRecord {
    kind: Option<String>,
    cwd: Option<String>,
    id: Option<String>,
    timestamp: Option<String>,
    name: Option<String>,
    role: Option<String>,
    text: Option<String>,
}

fn fast_scan_record(line: &[u8], raw: RawScanLine) -> Option<ScanRecord> {
    let (role, text) = match raw.message {
        Some(message) => {
            let role = message.role;
            if let Some(range) = message.content {
                let content = line.get(range.0..range.1)?;
                let first = content
                    .iter()
                    .copied()
                    .find(|byte| !byte.is_ascii_whitespace());
                if first == Some(b'{') {
                    // `ScanContent` 不接受 object content：回退通用解析以保持跳过坏行语义。
                    return None;
                }
            }
            let text = if matches!(role.as_deref(), Some("user") | Some("assistant")) {
                match message.content {
                    Some(range) => Some(extract_resume_content(line, range)?),
                    None => None,
                }
            } else {
                None
            };
            (role, text)
        }
        None => (None, None),
    };
    Some(ScanRecord {
        kind: raw.kind,
        cwd: raw.cwd,
        id: raw.id,
        timestamp: raw.timestamp,
        name: raw.name,
        role,
        text,
    })
}

fn serde_scan_record(record: ScanLine) -> ScanRecord {
    let role = record
        .message
        .as_ref()
        .and_then(|message| message.role.clone());
    let text = record.message.as_ref().and_then(ScanMessage::text);
    ScanRecord {
        kind: record.kind,
        cwd: record.cwd,
        id: record.id,
        timestamp: record.timestamp,
        name: record.name,
        role,
        text,
    }
}

fn line_is_blank(line: &[u8]) -> bool {
    line.iter()
        .all(|byte| matches!(byte, b' ' | b'\t' | b'\r' | b'\n'))
}

#[must_use]
pub fn scan_session_file(path: &std::path::Path) -> Option<SessionRow> {
    use std::io::BufRead as _;
    let file = std::fs::File::open(path).ok()?;
    let mut reader = std::io::BufReader::new(file);
    let mut buffer = Vec::new();
    let mut cwd = String::new();
    let mut session_id = String::new();
    let mut header_ms: Option<u128> = None;
    let mut last_activity_ms: Option<u128> = None;
    let mut message_count = 0usize;
    let mut summary: Option<String> = None;
    let mut name: Option<String> = None;
    // ref `session-manager.ts:845`：`allMessages.push(textContent)`，最后空格连接。
    let mut all_messages: Vec<String> = Vec::new();
    let mut header_seen = false;
    let mut first_line = true;
    loop {
        buffer.clear();
        if reader.read_until(b'\n', &mut buffer).ok()? == 0 {
            break;
        }
        let mut line: &[u8] = &buffer;
        if first_line {
            first_line = false;
            if let Some(rest) = line.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
                line = rest;
            }
        }
        if line_is_blank(line) {
            continue;
        }
        // 坏行走与 `SessionFile::read` 相同的“跳过继续”语义：一条截断/损坏的
        // 历史 entry 不应让整份会话从 `/resume` 列表消失。
        let record = match parse_raw_scan_line(line).and_then(|raw| fast_scan_record(line, raw)) {
            Some(record) => record,
            None => match serde_json::from_slice::<ScanLine>(line) {
                Ok(record) => serde_scan_record(record),
                Err(_not_json) => continue,
            },
        };
        // ref `session-manager.ts:809-813`：**第一条可解析条目必须是 `session`**，
        // 否则这个文件不算会话（返回 null，不列出来）。
        if !header_seen {
            if record.kind.as_deref() != Some("session") {
                break;
            }
            header_seen = true;
            cwd = record.cwd.unwrap_or_default();
            session_id = record.id.unwrap_or_default();
            header_ms = record.timestamp.as_deref().and_then(parse_rfc3339_ms);
            continue;
        }
        let kind = record.kind.as_deref();
        if kind == Some("session_info") {
            name = record
                .name
                .as_deref()
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_string);
        }
        if kind == Some("message") {
            message_count += 1;
            if let Some(stamp) = record.timestamp.as_deref() {
                if let Some(ms) = parse_rfc3339_ms(stamp) {
                    last_activity_ms = Some(last_activity_ms.map_or(ms, |prev| prev.max(ms)));
                }
            }
            let role = record.role.as_deref();
            if matches!(role, Some("user") | Some("assistant")) {
                if let Some(text) = record.text {
                    if !text.is_empty() {
                        all_messages.push(text.clone());
                    }
                    if summary.is_none() && role == Some("user") && !text.is_empty() {
                        summary = Some(text);
                    }
                }
            }
        }
    }
    if !header_seen {
        return None;
    }
    // ref `session-manager.ts:860-868`：最后活动时间 → 首行时间 → 文件 mtime。
    let modified_ms = last_activity_ms
        .or(header_ms)
        .or_else(|| {
            std::fs::metadata(path)
                .ok()
                .and_then(|meta| meta.modified().ok())
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|since| since.as_millis())
        })
        .unwrap_or(0);
    Some(SessionRow {
        path: path.to_path_buf(),
        id: session_id,
        name,
        summary,
        all_messages_text: all_messages.join(" "),
        cwd,
        message_count,
        modified_ms,
    })
}

/// 解析 `2026-01-01T00:00:00.000Z` 形式的 RFC3339 时间戳为毫秒。
///
/// 只支持会话文件里出现的固定形态（`YYYY-MM-DDTHH:MM:SS[.mmm]Z`）；其它形态返回 `None`
/// （调用方按 0 处理 ⇒ 时间显示为最旧，而不是 panic）。
#[must_use]
pub fn parse_rfc3339_ms(text: &str) -> Option<u128> {
    let bytes = text.as_bytes();
    if bytes.len() < 19 {
        return None;
    }
    let parse =
        |range: std::ops::Range<usize>| -> Option<i64> { text.get(range)?.parse::<i64>().ok() };
    let year = parse(0..4)?;
    let month = parse(5..7)?;
    let day = parse(8..10)?;
    let hour = parse(11..13)?;
    let minute = parse(14..16)?;
    let second = parse(17..19)?;
    let millis = text
        .get(19..)
        .filter(|rest| rest.starts_with('.'))
        .and_then(|rest| rest.get(1..4))
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(0);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    // 天数换算（Howard Hinnant 的 days_from_civil 简化版；不需要处理闰秒）。
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let secs = days * 86_400 + hour * 3_600 + minute * 60 + second;
    u128::try_from(secs).ok().map(|s| s * 1000 + millis as u128)
}

#[cfg(test)]
mod resume_list_tests {
    use super::{format_session_age, scan_sessions, shorten_path, ResumeSelector, SessionRow};

    /// `10mo` 对应的毫秒数（`format_session_age` 用 `days / 30` 算月）。
    const AGE_10_MONTHS_MS: u128 = 300 * 86_400_000;

    fn now_millis_for_test() -> u128 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|value| value.as_millis())
            .unwrap_or(0)
    }

    /// 会话文件里的 `content` 是**分块数组**（真机全是这种）：`/resume` 必须取出文本，
    /// 不能显示 `(no messages)`（P8e-19 真机缺陷）。字符串 content 也兼容。
    #[test]
    fn scan_sessions_reads_text_from_content_blocks() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("a.jsonl");
        let body = [
            r#"{"type":"session","version":3,"id":"s1","timestamp":"2026-10-01T00:00:00.000Z","cwd":"/w"}"#,
            r#"{"type":"message","timestamp":"2026-10-01T00:00:01.000Z","message":{"role":"user","content":[{"type":"text","text":"先 ls"},{"type":"text","text":"再读 AGENTS.md"}]}}"#,
            r#"{"type":"message","timestamp":"2026-10-01T00:00:02.000Z","message":{"role":"user","content":"第二句"}}"#,
        ]
        .join("\n");
        std::fs::write(&path, body).expect("写会话");

        let rows = scan_sessions(dir.path());
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].summary.as_deref(), Some("先 ls 再读 AGENTS.md"));
        assert_eq!(rows[0].message_count, 2);
    }

    /// `modified` 取**最后一条消息**的时间（ref `getMessageActivityTime`），不是首行时间。
    #[test]
    fn scan_sessions_uses_last_message_time() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("b.jsonl");
        let body = [
            r#"{"type":"session","version":3,"id":"s2","timestamp":"2026-10-01T00:00:00.000Z","cwd":"/w"}"#,
            r#"{"type":"message","timestamp":"2026-10-02T00:00:00.000Z","message":{"role":"assistant","content":[{"type":"text","text":"x"}]}}"#,
        ]
        .join("\n");
        std::fs::write(&path, body).expect("写会话");

        let rows = scan_sessions(dir.path());
        assert_eq!(rows.len(), 1);
        let header_ms = super::parse_rfc3339_ms("2026-10-01T00:00:00.000Z").expect("时间可解析");
        let last_ms = super::parse_rfc3339_ms("2026-10-02T00:00:00.000Z").expect("时间可解析");
        assert_eq!(rows[0].modified_ms, last_ms);
        assert!(rows[0].modified_ms > header_ms);
    }

    /// 首行不是 `session` 的文件不算会话（ref `session-manager.ts:809-813` 返回 null）。
    #[test]
    fn scan_sessions_skips_files_without_session_header() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            dir.path().join("c.jsonl"),
            r#"{"type":"message","timestamp":"2026-10-01T00:00:00.000Z","message":{"role":"user","content":"x"}}"#,
        )
        .expect("写会话");
        assert!(scan_sessions(dir.path()).is_empty());
    }

    /// 多行首条消息在列表行里必须压成一行（ref 把控制字符替换成空格）。
    #[test]
    fn row_normalizes_newlines_in_summary() {
        let mut selector = ResumeSelector::new();
        selector.sessions = vec![SessionRow {
            id: "sess".to_string(),
            path: std::path::PathBuf::from("/a.jsonl"),
            name: None,
            summary: Some("第一行\n第二行".to_string()),
            all_messages_text: String::new(),
            cwd: String::new(),
            message_count: 1,
            modified_ms: now_millis_for_test(),
        }];
        let lines = selector.lines(60);
        let row = lines
            .iter()
            .find(|l| l.starts_with("› "))
            .expect("应有选中行");
        assert!(!row.contains('\n'), "{row:?}");
        assert!(row.starts_with("› 第一行 第二行"), "{row:?}");
    }

    /// T38 golden：`All` 作用域下列出一行（`› (no messages) … <cwd> 1 9mo`）。
    #[test]
    fn all_scope_row_matches_t38() {
        let mut selector = ResumeSelector::new();
        selector.all_scopes = true;
        selector.home = "/root".to_string();
        selector.sessions = vec![SessionRow {
            id: "sess".to_string(),
            path: std::path::PathBuf::from("/tmp/s.jsonl"),
            name: None,
            summary: None,
            all_messages_text: String::new(),
            cwd: "/tmp/tui-T38-resume-list-abc/work".to_string(),
            message_count: 1,
            // 时间戳用**相对现在**的固定偏移：绝对日期会让"9mo"这类断言随时间失效
            // （2026-10-28 起 2026-01-01 已跨到 10mo，测试就会假失败）。
            modified_ms: now_millis_for_test() - AGE_10_MONTHS_MS,
        }];
        let lines = selector.lines(100);
        let row = lines
            .iter()
            .find(|l| l.starts_with("› "))
            .expect("应有选中行");
        assert!(row.starts_with("› (no messages) "), "{row:?}");
        assert!(
            row.ends_with("/tmp/tui-T38-resume-list-abc/work 1 10mo"),
            "{row:?}"
        );
        assert_eq!(row.chars().count(), 100, "行宽应等于面板宽度：{row:?}");
    }

    /// 相对时间分档（ref `formatSessionDate:35-52`）：now / Nm / Nh / Nd / Nw / Nmo / Ny。
    #[test]
    fn age_buckets_match_ref() {
        let now = 1_000_000_000_000u128;
        assert_eq!(format_session_age(now, now - 30_000), "now");
        assert_eq!(format_session_age(now, now - 5 * 60_000), "5m");
        assert_eq!(format_session_age(now, now - 3 * 3_600_000), "3h");
        assert_eq!(format_session_age(now, now - 2 * 86_400_000), "2d");
        assert_eq!(format_session_age(now, now - 14 * 86_400_000), "2w");
        assert_eq!(format_session_age(now, now - 100 * 86_400_000), "3mo");
        assert_eq!(format_session_age(now, now - 400 * 86_400_000), "1y");
    }

    /// `~` 缩短只替换 HOME 前缀；路径不是 HOME 子目录时原样返回。
    #[test]
    fn shorten_path_only_under_home() {
        assert_eq!(shorten_path("/root/projects/x", "/root"), "~/projects/x");
        assert_eq!(shorten_path("/tmp/x", "/root"), "/tmp/x");
        assert_eq!(shorten_path("/root", "/root"), "~");
    }

    /// `Current Folder` 作用域只保留 `cwd` 相同的会话。
    #[test]
    fn current_folder_filters_by_cwd() {
        let mut selector = ResumeSelector::new();
        selector.current_cwd = "/w1".to_string();
        // ref `session-manager.ts:1904-1906`：只有**自定义**会话目录才按 header cwd 过滤；
        // 默认分区目录里列出全部（目录改名后旧 header 的 cwd 不同也照样出现）。
        selector.filter_cwd = true;
        selector.sessions = vec![
            SessionRow {
                id: "sess".to_string(),
                path: std::path::PathBuf::from("/a.jsonl"),
                name: None,
                summary: Some("a".into()),
                all_messages_text: String::new(),
                cwd: "/w1".into(),
                message_count: 2,
                modified_ms: 2,
            },
            SessionRow {
                id: "sess".to_string(),
                path: std::path::PathBuf::from("/b.jsonl"),
                name: None,
                summary: Some("b".into()),
                all_messages_text: String::new(),
                cwd: "/w2".into(),
                message_count: 3,
                modified_ms: 1,
            },
        ];
        assert_eq!(selector.visible_indices(), vec![0]);
        selector.all_scopes = true;
        assert_eq!(selector.visible_indices(), vec![0, 1]);
    }

    /// 上下键必须能在 `/resume` 列表里移动选中项（真机：多个会话时按上下键没反应）。
    /// ref `session-selector.ts:614-626`：到头**夹住**、不环绕。
    #[test]
    fn resume_selection_moves_with_arrow_keys() {
        let mut selector = ResumeSelector::new();
        selector.filter_cwd = false;
        selector.sessions = (0..3)
            .map(|i| SessionRow {
                id: "sess".to_string(),
                path: std::path::PathBuf::from(format!("/s{i}.jsonl")),
                name: None,
                summary: Some(format!("会话 {i}")),
                cwd: "/w".into(),
                all_messages_text: String::new(),
                message_count: 1,
                modified_ms: 10 - i as u128,
            })
            .collect();

        let cursor_row = |sel: &ResumeSelector| {
            sel.lines(80)
                .into_iter()
                .find(|line| line.starts_with("› "))
                .unwrap_or_default()
        };
        assert!(
            cursor_row(&selector).starts_with("› 会话 0"),
            "初始选中第 1 条"
        );

        selector.move_down();
        assert!(
            cursor_row(&selector).starts_with("› 会话 1"),
            "下键到第 2 条"
        );
        selector.move_down();
        selector.move_down();
        assert!(cursor_row(&selector).starts_with("› 会话 2"), "到底后夹住");
        selector.move_up();
        assert!(
            cursor_row(&selector).starts_with("› 会话 1"),
            "上键回第 2 条"
        );
        selector.move_up();
        selector.move_up();
        assert!(cursor_row(&selector).starts_with("› 会话 0"), "到顶后夹住");
    }

    /// 空列表时上下键不 panic、`selected` 保持 0。
    #[test]
    fn resume_selection_on_empty_list_is_safe() {
        let mut selector = ResumeSelector::new();
        selector.move_down();
        selector.move_up();
        selector.page_down(10);
        assert_eq!(selector.selected, 0);
        assert!(selector.selected_path().is_none());
    }

    /// 默认会话目录（`filter_cwd = false`）：**不**按 header cwd 过滤。
    /// 真机缺陷（OI-2）：`~/Desktop/Colibrì` 改名成 `colibri` 后，旧会话 header 里还是
    /// 老路径，`/resume` 里整个消失。ref 的行为是照列（`list()` 在默认目录下不过滤）。
    #[test]
    fn default_session_dir_does_not_filter_by_header_cwd() {
        let mut selector = ResumeSelector::new();
        selector.current_cwd = "/work/colibri".to_string();
        selector.filter_cwd = false;
        selector.sessions = vec![SessionRow {
            id: "sess".to_string(),
            path: std::path::PathBuf::from("/a.jsonl"),
            name: None,
            summary: Some("old".into()),
            all_messages_text: String::new(),
            cwd: "/work/Colibrì".into(),
            message_count: 7,
            modified_ms: 2,
        }];
        assert_eq!(selector.visible_indices(), vec![0]);
    }
}

/// 读取会话文件里"要重放到屏幕上的消息"（`/resume` 用）：`(是否助手, 文本)`。
///
/// 只取**有正文**的 user / assistant 消息（ref 重放历史时也是按消息渲染；
/// tool 结果、system、thinking 等本切片不重放，登记为待办）。
///
/// # Errors
/// 文件读不了或不是合法会话 JSONL 时返回错误描述。
pub fn replay_messages(path: &std::path::Path) -> Result<Vec<(bool, String)>, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|error| format!("读取 {} 失败：{error}", path.display()))?;
    let mut out = Vec::new();
    for line in text.lines() {
        let Ok(record) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if record.get("type").and_then(|v| v.as_str()) != Some("message") {
            continue;
        }
        let Some(message) = record.get("message") else {
            continue;
        };
        let role = message
            .get("role")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        let text_of = |content: &serde_json::Value| -> Option<String> {
            if let Some(s) = content.as_str() {
                return Some(s.trim().to_string());
            }
            let blocks = content.as_array()?;
            let mut parts = Vec::new();
            for block in blocks {
                if block.get("type").and_then(|v| v.as_str()) == Some("text") {
                    if let Some(s) = block.get("text").and_then(|v| v.as_str()) {
                        parts.push(s.to_string());
                    }
                }
            }
            if parts.is_empty() {
                None
            } else {
                Some(parts.join("\n").trim().to_string())
            }
        };
        match role {
            "user" => {
                if let Some(parts) = message.get("content").and_then(text_of) {
                    if !parts.is_empty() {
                        out.push((false, parts));
                    }
                }
            }
            "assistant" => {
                if let Some(parts) = message.get("content").and_then(text_of) {
                    if !parts.is_empty() {
                        out.push((true, parts));
                    }
                }
            }
            other => {
                let _ = other;
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod replay_tests {
    use super::replay_messages;

    /// 只取 user/assistant 的正文；system、tool、thinking 不重放。
    #[test]
    fn replays_only_user_and_assistant_text() {
        let dir = std::env::temp_dir().join(format!("pi-rs-replay-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("建目录");
        let path = dir.join("s.jsonl");
        let lines = [
            r#"{"type":"session","version":3,"id":"x","timestamp":"2026-01-01T00:00:00.000Z","cwd":"/w"}"#,
            r#"{"type":"message","id":"1","parentId":null,"timestamp":"t","message":{"role":"system","content":"","timestamp":1}}"#,
            r#"{"type":"message","id":"2","parentId":"1","timestamp":"t","message":{"role":"user","content":"hello from seeded session","timestamp":2}}"#,
            r#"{"type":"message","id":"3","parentId":"2","timestamp":"t","message":{"role":"assistant","content":[{"type":"text","text":"seeded assistant reply"}],"api":"openai-completions","provider":"p","model":"m","usage":{"input":1,"output":1,"cacheRead":0,"cacheWrite":0,"reasoning":0,"totalTokens":2,"cost":{"input":0.0,"output":0.0,"cacheRead":0.0,"cacheWrite":0.0,"total":0.0}},"stopReason":"stop","timestamp":3}}"#,
            r#"{"type":"message","id":"4","parentId":"3","timestamp":"t","message":{"role":"tool","content":"tool out","timestamp":4}}"#,
        ];
        std::fs::write(&path, lines.join("\n") + "\n").expect("写文件");
        let replayed = replay_messages(&path).expect("可读");
        assert_eq!(
            replayed,
            vec![
                (false, "hello from seeded session".to_string()),
                (true, "seeded assistant reply".to_string()),
            ]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// 会话累计用量（`/resume` 之后 footer 要显示它）。
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct SessionUsageTotals {
    /// 输入 token 累计。
    pub input: u64,
    /// 输出 token 累计。
    pub output: u64,
    /// 费用累计（美元）。
    pub cost: f64,
}

/// 累加会话里所有 assistant 消息的 `usage`（input/output/`cost.total`）。
///
/// # Errors
/// 文件读不了时返回错误描述；单行解析失败**跳过**（会话文件是外部输入）。
pub fn session_usage(path: &std::path::Path) -> Result<SessionUsageTotals, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|error| format!("读取 {} 失败：{error}", path.display()))?;
    let mut totals = SessionUsageTotals::default();
    for line in text.lines() {
        let Ok(record) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let Some(message) = record.get("message") else {
            continue;
        };
        if message.get("role").and_then(|v| v.as_str()) != Some("assistant") {
            continue;
        }
        let Some(usage) = message.get("usage") else {
            continue;
        };
        totals.input += usage
            .get("input")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0);
        totals.output += usage
            .get("output")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0);
        totals.cost += usage
            .get("cost")
            .and_then(|c| c.get("total"))
            .and_then(serde_json::Value::as_f64)
            .unwrap_or(0.0);
    }
    Ok(totals)
}

/// `/tree` 的一行（P7-7e1/e2）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeRow {
    /// 行前缀里的类型标记：`[system]` / `user:` / `assistant:` 等。
    pub kind: TreeRowKind,
    /// 该条目上的标签（ref 的 `labelsById`，来自 `label` 条目）；`None` = 无标签。
    pub label: Option<String>,
    /// 条目 id（`label` 条目的 `targetId` 指向它）。
    pub id: String,
    /// 父条目 id（会话条目的 `parentId`；根为 `None`）。
    pub parent_id: Option<String>,
    /// 标签写入时间（`label` 条目的 `timestamp`，已格式化为 `HH:MM` 或 `M/D HH:MM`）。
    pub label_time: Option<String>,
    /// 内容摘要（已去除换行并截断到适合宽度前）。
    pub text: String,
}

/// `/tree` 行类型（决定前缀文案）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TreeRowKind {
    /// system 消息：`[system]`。
    System,
    /// 用户消息：`user: …`。
    User,
    /// 助手消息：`assistant: …`。
    Assistant,
    /// 其它（tool 结果等）：`tool: …`。
    Other,
}

/// `/tree` 头部帮助项（ref `tree-selector.ts:1225-1244` 的 `TREE_HELP_ITEMS`，按 ref 顺序）。
const TREE_HELP_ITEMS: &[&str] = &[
    "↑/↓ move",
    "←/→ page",
    "ctrl+←/→ branch",
    "ctrl+x copy",
    "shift+l label",
    "shift+t label time",
    "filters ctrl+d/t/u/l/a",
    "cycle ctrl+o/shift+ctrl+o",
];

/// 把 label 条目的 ISO 时间戳格式化成 `HH:MM`（同日）/ `M/D HH:MM`（同年）/ `YY/M/D HH:MM`
/// （ref `tree-selector.ts:862-884` 的 `formatLabelTimestamp`）。解析失败时返回空串。
#[must_use]
pub fn format_label_timestamp(iso: &str, offset_minutes: i32, now_ms: u128) -> String {
    // ref `tree-selector.ts:862-884` 的 `formatLabelTimestamp`，三档：
    // 同一天 ⇒ `HH:MM`；同年 ⇒ `M/D HH:MM`；其它 ⇒ `YY/M/D HH:MM`。时间按**本地时区**显示。
    let Some(ms) = parse_rfc3339_ms(iso) else {
        return String::new();
    };
    let shifted = shift_minutes(ms, offset_minutes);
    let local_now = shift_minutes(now_ms, offset_minutes);
    let (year, month, day, hour, minute) = civil_from_ms(shifted);
    let (now_year, now_month, now_day, _, _) = civil_from_ms(local_now);
    if (year, month, day) == (now_year, now_month, now_day) {
        format!("{hour:02}:{minute:02}")
    } else if year == now_year {
        format!("{month}/{day} {hour:02}:{minute:02}")
    } else {
        format!("{:02}/{month}/{day} {hour:02}:{minute:02}", year % 100)
    }
}

/// 把时间戳按分钟偏移平移（负值按 0 处理，避免溢出）。
fn shift_minutes(ms: u128, offset_minutes: i32) -> u128 {
    let offset = i64::from(offset_minutes) * 60_000;
    let shifted = ms as i128 + i128::from(offset);
    u128::try_from(shifted.max(0)).unwrap_or(0)
}

/// epoch 毫秒 → `(年, 月, 日, 时, 分)`（civil，UTC 语义；时区由调用方先平移）。
#[must_use]
pub fn civil_from_ms(ms: u128) -> (i64, u32, u32, u32, u32) {
    let secs = (ms / 1000) as i64;
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let hour = (rem / 3600) as u32;
    let minute = ((rem % 3600) / 60) as u32;
    (year, month, day, hour, minute)
}

/// 天数（自 1970-01-01）→ 公历日期（Howard Hinnant 的 `civil_from_days`）。
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = if month <= 2 { y + 1 } else { y };
    (year, month, day)
}

/// `+0800` / `-0430` → 分钟；**按字符**解析，非"符号 + 4 位 ASCII 数字"一律 `None`。
///
/// 旧实现按**字节**切片（`digits[..2]`），`date +%z` 若返回含多字节字符的内容就会
/// panic（`end byte index 2 is not a char boundary`）——见 `p78a_offset_panic_tests`。
fn parse_utc_offset_compact(text: &str) -> Option<i32> {
    let mut chars = text.chars();
    let sign = match chars.next()? {
        '+' => 1,
        '-' => -1,
        _other => return None,
    };
    let digits: Vec<i32> = chars
        .map(|ch| ch.to_digit(10).and_then(|value| i32::try_from(value).ok()))
        .collect::<Option<Vec<i32>>>()?;
    if digits.len() != 4 {
        return None;
    }
    Some(sign * (digits[0] * 600 + digits[1] * 60 + digits[2] * 10 + digits[3]))
}

/// 本机 UTC 偏移（分钟）。通过 `date +%z` **取一次**并缓存；取不到时按 0（UTC）处理。
///
/// 用外部 `date` 是因为本项目不允许引入时区库/`libc`；`%z` 是 POSIX 标准输出。
#[must_use]
pub fn local_utc_offset_minutes() -> i32 {
    static CACHED: std::sync::OnceLock<i32> = std::sync::OnceLock::new();
    *CACHED.get_or_init(|| {
        let output = std::process::Command::new("date").arg("+%z").output();
        let Ok(output) = output else {
            return 0;
        };
        let text = String::from_utf8_lossy(&output.stdout);
        parse_utc_offset_compact(text.trim()).unwrap_or(0)
    })
}

/// `/tree` 头部块（标题 + 折行帮助 + 搜索行 + 边框 + 空行）；`/tree` 与其子面板共用。
fn tree_header_lines(width: usize) -> Vec<String> {
    let border = "─".repeat(width);
    let mut lines = vec!["   Session Tree".to_string()];
    lines.extend(wrap_help_items(TREE_HELP_ITEMS, width));
    lines.push("  Type to search:".to_string());
    lines.push(border);
    lines.push(String::new());
    lines
}

/// 把帮助项按 `width` 折行（ref `tree-selector.ts:1196-1220` 的 `TreeHelp.render`）：
/// 每行以两空格开头、项之间用 ` · ` 连接；放不下就换行（**换行而不是截断**）。
fn wrap_help_items(items: &[&str], width: usize) -> Vec<String> {
    const INDENT: &str = "  ";
    const SEPARATOR: &str = " · ";
    let mut lines = Vec::new();
    let mut current = String::new();
    for item in items {
        let candidate = if current.is_empty() {
            format!("{INDENT}{item}")
        } else {
            format!("{current}{SEPARATOR}{item}")
        };
        if current.is_empty() || pi_tui::display_width(&candidate) <= width {
            current = candidate;
            continue;
        }
        lines.push(current.trim_end().to_string());
        current = format!("{INDENT}{item}");
    }
    if !current.is_empty() {
        lines.push(current.trim_end().to_string());
    }
    lines
}

/// `/tree` 选择器的派生状态缓存（随 rows/folded/filter_mode 变化重建一次）。
#[derive(Debug, Clone)]
struct TreeCache {
    rows_ptr: usize,
    rows_len: usize,
    first_id: Option<String>,
    last_id: Option<String>,
    filter_mode: TreeFilterMode,
    folded: std::collections::BTreeSet<String>,
    parent: Vec<Option<usize>>,
    parent_exists: Vec<bool>,
    sibling_count: Vec<usize>,
    foldable: Vec<bool>,
    visible: Vec<usize>,
    visible_pos: Vec<Option<usize>>,
    first_child_after: Vec<Option<usize>>,
}

/// `/tree` 选择器状态（本切片只做首屏与行渲染）。
#[derive(Debug)]
pub struct TreeSelector {
    /// 已加载的树行。
    pub rows: Vec<TreeRow>,
    /// 选中下标（末行 = 最新）。
    pub selected: usize,
    /// 过滤模式（ref `tree-selector.ts:112` 的 `filterMode`，默认 `default`）。
    pub filter_mode: TreeFilterMode,
    /// 是否显示标签时间戳（ref `:116` 的 `showLabelTimestamps`，`shift+t` 切换）。
    pub show_label_timestamps: bool,
    /// 已折叠的条目 id（ref `:117` 的 `foldedNodes`，`ctrl+←` 折叠 / `ctrl+→` 展开）。
    pub folded: std::collections::BTreeSet<String>,
    /// 一屏最多显示多少行（ref `:111` 的 `maxVisibleLines`；T61 实测 = `rows/2` = 15）。
    pub max_visible: usize,
    cache: std::cell::RefCell<Option<TreeCache>>,
}

impl Clone for TreeSelector {
    fn clone(&self) -> Self {
        Self {
            rows: self.rows.clone(),
            selected: self.selected,
            filter_mode: self.filter_mode,
            show_label_timestamps: self.show_label_timestamps,
            folded: self.folded.clone(),
            max_visible: self.max_visible,
            cache: std::cell::RefCell::new(None),
        }
    }
}

impl PartialEq for TreeSelector {
    fn eq(&self, other: &Self) -> bool {
        self.rows == other.rows
            && self.selected == other.selected
            && self.filter_mode == other.filter_mode
            && self.show_label_timestamps == other.show_label_timestamps
            && self.folded == other.folded
            && self.max_visible == other.max_visible
    }
}

impl Eq for TreeSelector {}

/// `/tree` 的过滤模式（ref `tree-selector.ts:1049-1085` 的循环顺序）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TreeFilterMode {
    /// 默认（含工具结果）。
    Default,
    /// 去掉工具结果。
    NoTools,
    /// 只看用户消息。
    UserOnly,
    /// 只看有 label 的条目（本项目未实现 label ⇒ 恒为空）。
    LabeledOnly,
    /// 全部条目。
    All,
}

impl TreeFilterMode {
    /// 下一个模式（ref `:1080-1085` 的正向循环）。
    #[must_use]
    pub fn next(self) -> Self {
        match self {
            TreeFilterMode::Default => TreeFilterMode::NoTools,
            TreeFilterMode::NoTools => TreeFilterMode::UserOnly,
            TreeFilterMode::UserOnly => TreeFilterMode::LabeledOnly,
            TreeFilterMode::LabeledOnly => TreeFilterMode::All,
            TreeFilterMode::All => TreeFilterMode::Default,
        }
    }

    /// 状态标签（ref `:647-667` 的 `getStatusLabels`）：`default` 无标签。
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            TreeFilterMode::Default => "",
            TreeFilterMode::NoTools => " [no-tools]",
            TreeFilterMode::UserOnly => " [user]",
            TreeFilterMode::LabeledOnly => " [labeled]",
            TreeFilterMode::All => " [all]",
        }
    }
}

impl TreeSelector {
    /// 新建；默认选中最后一行（ref 打开时定位到当前叶子）。
    #[must_use]
    pub fn new(rows: Vec<TreeRow>) -> Self {
        let selected = rows.len().saturating_sub(1);
        Self {
            rows,
            selected,
            filter_mode: TreeFilterMode::Default,
            show_label_timestamps: false,
            folded: std::collections::BTreeSet::new(),
            max_visible: 15,
            cache: std::cell::RefCell::new(None),
        }
    }

    fn build_cache(&self) -> TreeCache {
        let rows = &self.rows;
        let len = rows.len();
        let index_by_id: std::collections::HashMap<&str, usize> = rows
            .iter()
            .enumerate()
            .map(|(index, row)| (row.id.as_str(), index))
            .collect();
        let mut child_count: std::collections::HashMap<&str, usize> =
            std::collections::HashMap::new();
        for row in rows {
            if let Some(parent) = row.parent_id.as_deref() {
                *child_count.entry(parent).or_insert(0) += 1;
            }
        }
        let mut parent = vec![None; len];
        let mut parent_exists = vec![false; len];
        let mut sibling_count = vec![0usize; len];
        let mut has_child = vec![false; len];
        let mut foldable = vec![false; len];
        for (index, row) in rows.iter().enumerate() {
            if let Some(parent_id) = row.parent_id.as_deref() {
                parent[index] = index_by_id.get(parent_id).copied();
                parent_exists[index] = parent[index].is_some();
                sibling_count[index] = child_count.get(parent_id).copied().unwrap_or(0);
            }
            has_child[index] = child_count.get(row.id.as_str()).copied().unwrap_or(0) > 0;
            foldable[index] =
                has_child[index] && (!parent_exists[index] || sibling_count[index] > 1);
        }
        // 折叠只在祖先被折叠时隐藏后代；用带备忘的父链遍历，避免深链 O(N²)。
        let folded_ids: std::collections::HashSet<&str> =
            self.folded.iter().map(String::as_str).collect();
        let mut is_folded = vec![false; len];
        for (index, row) in rows.iter().enumerate() {
            is_folded[index] = folded_ids.contains(row.id.as_str());
        }
        let mut state = vec![0u8; len];
        let mut hidden_value = vec![false; len];
        for start in 0..len {
            if state[start] != 0 {
                continue;
            }
            let mut chain = Vec::new();
            let mut cursor = Some(start);
            let base = loop {
                let Some(index) = cursor else {
                    break false;
                };
                if state[index] == 2 {
                    break hidden_value[index];
                }
                if state[index] == 1 {
                    break false;
                }
                state[index] = 1;
                chain.push(index);
                match parent[index] {
                    None => break false,
                    Some(parent_index) => {
                        if is_folded[parent_index] {
                            break true;
                        }
                        cursor = Some(parent_index);
                    }
                }
            };
            for index in chain.into_iter().rev() {
                state[index] = 2;
                hidden_value[index] = base;
            }
        }
        let mut visible = Vec::new();
        let mut visible_pos = vec![None; len];
        for (index, row) in rows.iter().enumerate() {
            if hidden_value[index] {
                continue;
            }
            let keep = match self.filter_mode {
                TreeFilterMode::Default => true,
                TreeFilterMode::NoTools => row.kind != TreeRowKind::Other,
                TreeFilterMode::UserOnly => row.kind == TreeRowKind::User,
                TreeFilterMode::LabeledOnly => false,
                TreeFilterMode::All => true,
            };
            if keep {
                visible_pos[index] = Some(visible.len());
                visible.push(index);
            }
        }
        let mut first_child_after = vec![None; len];
        let mut first_child_by_parent: std::collections::HashMap<&str, usize> =
            std::collections::HashMap::new();
        for index in (0..len).rev() {
            first_child_after[index] = first_child_by_parent.get(rows[index].id.as_str()).copied();
            if let Some(parent_id) = rows[index].parent_id.as_deref() {
                first_child_by_parent.insert(parent_id, index);
            }
        }
        TreeCache {
            rows_ptr: rows.as_ptr() as usize,
            rows_len: len,
            first_id: rows.first().map(|row| row.id.clone()),
            last_id: rows.last().map(|row| row.id.clone()),
            filter_mode: self.filter_mode,
            folded: self.folded.clone(),
            parent,
            parent_exists,
            sibling_count,
            foldable,
            visible,
            visible_pos,
            first_child_after,
        }
    }

    fn ensure_cache(&self) {
        let rebuild = {
            let borrowed = self.cache.borrow();
            match borrowed.as_ref() {
                None => true,
                Some(cache) => {
                    cache.rows_len != self.rows.len()
                        || cache.rows_ptr != self.rows.as_ptr() as usize
                        || cache.first_id.as_deref() != self.rows.first().map(|row| row.id.as_str())
                        || cache.last_id.as_deref() != self.rows.last().map(|row| row.id.as_str())
                        || cache.filter_mode != self.filter_mode
                        || cache.folded != self.folded
                }
            }
        };
        if rebuild {
            let cache = self.build_cache();
            *self.cache.borrow_mut() = Some(cache);
        }
    }

    /// 当前过滤模式下可见的行下标（ref `:360-380` 的 `passesFilter` 分支）。
    #[must_use]
    pub fn visible_indices(&self) -> Vec<usize> {
        self.ensure_cache();
        self.cache
            .borrow()
            .as_ref()
            .map(|cache| cache.visible.clone())
            .unwrap_or_default()
    }

    /// 当前选中条目在**全量行**里的下标（过滤切换时用它保持选中同一条）。
    fn selected_absolute(&self) -> Option<usize> {
        self.ensure_cache();
        let borrowed = self.cache.borrow();
        let cache = borrowed.as_ref()?;
        let pos = self.selected.min(cache.visible.len().saturating_sub(1));
        cache.visible.get(pos).copied()
    }

    /// 换过滤模式后重新定位选中项：**优先停在同一行**，该行被过滤掉才夹取。
    ///
    /// T44/T46 golden 实测：`ctrl+o` 之后光标仍在 `user: say hi`；`ctrl+d` 切回默认后
    /// 光标也仍在 `user: say hi`（不是回到第 0 行）。
    fn reselect(&mut self, absolute: Option<usize>) {
        self.ensure_cache();
        let next = {
            let borrowed = self.cache.borrow();
            let Some(cache) = borrowed.as_ref() else {
                return;
            };
            let len = cache.visible.len();
            match absolute {
                Some(target) => cache
                    .visible_pos
                    .get(target)
                    .and_then(|position| *position)
                    .unwrap_or_else(|| self.selected.min(len.saturating_sub(1))),
                None => self.selected.min(len.saturating_sub(1)),
            }
        };
        self.selected = next;
    }

    /// 上翻一页（ref `:1026-1028`：`selected - maxVisibleLines`，夹 0）。
    pub fn page_up(&mut self, step: usize) {
        self.selected = self.selected.saturating_sub(step.max(1));
    }

    /// 下翻一页（ref `:1029-1031`：`selected + maxVisibleLines`，夹末行）。
    pub fn page_down(&mut self, step: usize) {
        self.ensure_cache();
        let last = self
            .cache
            .borrow()
            .as_ref()
            .map_or(0, |cache| cache.visible.len().saturating_sub(1));
        self.selected = (self.selected + step.max(1)).min(last);
    }

    /// 选中条目是否有子节点（`isFoldable`）。
    #[must_use]
    pub fn is_foldable(&self, index: usize) -> bool {
        self.ensure_cache();
        self.cache
            .borrow()
            .as_ref()
            .and_then(|cache| cache.foldable.get(index).copied())
            .unwrap_or(false)
    }

    /// `ctrl+←`（ref `:1010-1017` 的 `foldOrUp`）：
    /// 选中项可折叠且未折叠 ⇒ 折叠；否则跳到**所在分支段的起点**（最靠根的那一层）。
    pub fn fold_or_up(&mut self) {
        self.ensure_cache();
        let (index, foldable, folded, root) = {
            let borrowed = self.cache.borrow();
            let Some(cache) = borrowed.as_ref() else {
                return;
            };
            let Some(&index) = cache.visible.get(self.selected) else {
                return;
            };
            let mut root = index;
            let mut cursor = cache.parent[index];
            while let Some(pos) = cursor {
                root = pos;
                cursor = cache.parent[pos];
            }
            (
                index,
                cache.foldable[index],
                self.folded.contains(&self.rows[index].id),
                root,
            )
        };
        if foldable && !folded {
            let id = self.rows[index].id.clone();
            self.folded.insert(id);
            self.reselect(Some(index));
            return;
        }
        self.reselect(Some(root));
    }

    /// `ctrl+→`（ref `:1018-1025` 的 `unfoldOrDown`）：已折叠 ⇒ 展开；否则下移到子分支起点。
    pub fn unfold_or_down(&mut self) {
        self.ensure_cache();
        let (index, folded, child) = {
            let borrowed = self.cache.borrow();
            let Some(cache) = borrowed.as_ref() else {
                return;
            };
            let Some(&index) = cache.visible.get(self.selected) else {
                return;
            };
            (
                index,
                self.folded.contains(&self.rows[index].id),
                cache.first_child_after[index],
            )
        };
        if folded {
            let id = self.rows[index].id.clone();
            self.folded.remove(&id);
            self.reselect(Some(index));
            return;
        }
        if let Some(pos) = child {
            self.reselect(Some(pos));
        }
    }

    /// 切换"显示标签时间戳"（ref `:1098` 的 `app.tree.toggleLabelTimestamp`）。
    pub fn toggle_label_timestamps(&mut self) {
        self.show_label_timestamps = !self.show_label_timestamps;
    }

    /// 直选/切换过滤模式（ref `:1049-1069`：再按一次同一个键就回到 `default`）。
    pub fn set_filter(&mut self, mode: TreeFilterMode) {
        let absolute = self.selected_absolute();
        self.filter_mode = if self.filter_mode == mode {
            TreeFilterMode::Default
        } else {
            mode
        };
        self.reselect(absolute);
    }

    /// 切回默认过滤（`ctrl+d`，ref `:1049-1053`）。
    pub fn reset_filter(&mut self) {
        let absolute = self.selected_absolute();
        self.filter_mode = TreeFilterMode::Default;
        self.reselect(absolute);
    }

    /// 反向循环过滤模式（ref `:1072-1077`：`default → all → labeled-only → user-only → no-tools → default`）。
    pub fn cycle_filter_back(&mut self) {
        let absolute = self.selected_absolute();
        self.filter_mode = match self.filter_mode {
            TreeFilterMode::Default => TreeFilterMode::All,
            TreeFilterMode::All => TreeFilterMode::LabeledOnly,
            TreeFilterMode::LabeledOnly => TreeFilterMode::UserOnly,
            TreeFilterMode::UserOnly => TreeFilterMode::NoTools,
            TreeFilterMode::NoTools => TreeFilterMode::Default,
        };
        self.reselect(absolute);
    }

    /// 切换过滤模式（ref `:1080-1085`：清空折叠状态后重新过滤）。
    pub fn cycle_filter(&mut self) {
        let absolute = self.selected_absolute();
        self.filter_mode = self.filter_mode.next();
        self.reselect(absolute);
    }

    /// 上移（夹在 0，不环绕：ref 的树列表是普通列表语义）。
    pub fn move_up(&mut self) {
        self.selected = self.selected.saturating_sub(1);
    }

    /// 可见行数（`move_down` 的夹取上限）。
    fn visible_len(&self) -> usize {
        self.ensure_cache();
        self.cache
            .borrow()
            .as_ref()
            .map_or(0, |cache| cache.visible.len())
    }

    /// 下移（夹在末行）。
    pub fn move_down(&mut self) {
        let last = self.visible_len().saturating_sub(1);
        self.selected = (self.selected + 1).min(last);
    }

    /// 面板行（**不含**上下边框；边框由 `render_all` 画）。
    ///
    /// 布局照 `tree-selector.ts`：标题 `   Session Tree`、两行帮助、`  Type to search:`
    /// （都装在头部边框块里），随后空行、列表、计数 `  (i/n)`、空行。
    #[must_use]
    pub fn lines(&self, width: usize) -> Vec<String> {
        let mut lines = tree_header_lines(width);
        self.ensure_cache();
        let borrowed = self.cache.borrow();
        let Some(cache) = borrowed.as_ref() else {
            return lines;
        };
        let visible = &cache.visible;
        // ref `:671-676`：**过滤后**为空也走 `No entries found` + `(0/0)<labels>`。
        if visible.is_empty() {
            lines.push("  No entries found".to_string());
            lines.push(format!("  (0/0){}", self.filter_mode.label()));
            lines.push(String::new());
            return lines;
        }
        // 选中项夹在可见范围内（过滤后行数变少时不能出现 `(3/1)`）。
        let selected = self.selected.min(visible.len().saturating_sub(1));
        // 只渲染**一屏窗口**（ref `:678-690`：`start = clamp(selected - max/2, 0, len - max)`）。
        // 此前把全部行都画出来，长列表会把整屏顶掉（T61 实测：40 条时面板占满屏幕）。
        let max_visible = self.max_visible.max(1);
        let start = selected
            .saturating_sub(max_visible / 2)
            .min(visible.len().saturating_sub(max_visible));
        let end = (start + max_visible).min(visible.len());
        for (pos, index) in visible.iter().enumerate().skip(start).take(end - start) {
            let row = &self.rows[*index];
            let cursor = if pos == selected { "› " } else { "  " };
            let mut prefix = tree_row_with_label(row, row.label.as_deref());
            if self.show_label_timestamps {
                if let (Some(_), Some(stamp)) = (row.label.as_ref(), row.label_time.as_ref()) {
                    // ref `:747-749`：标签之后、正文之前插入 `HH:MM `。
                    if let Some(rest) = prefix
                        .strip_prefix(&format!("[{}] ", row.label.clone().unwrap_or_default()))
                    {
                        prefix =
                            format!("[{}] {stamp} {rest}", row.label.clone().unwrap_or_default());
                    }
                }
            }
            // 折叠标记（ref `:726-740` 的 `isFolded ? "⊞" : foldable ? "⊟" : "─"`）：
            // 根节点（父条目不在树里）**只有折叠时**才画 `⊞`，展开时不画标记。
            let is_root = !cache.parent_exists[*index];
            let siblings = cache.sibling_count[*index];
            let fold_marker = if self.folded.contains(&row.id) {
                "⊞ "
            } else if is_root || siblings <= 1 {
                ""
            } else if cache.foldable[*index] {
                "⊟ "
            } else {
                "─ "
            };
            lines.push(format!("{cursor}{fold_marker}• {prefix}"));
        }
        let label_time_flag = if self.show_label_timestamps {
            " [+label time]"
        } else {
            ""
        };
        lines.push(format!(
            "  ({}/{}){}{label_time_flag}",
            selected + 1,
            visible.len(),
            self.filter_mode.label()
        ));
        lines.push(String::new());
        lines
    }
}

enum TreeLineEvent {
    Label {
        target_id: String,
        label: Option<String>,
        timestamp: Option<String>,
    },
    Message {
        row: TreeRow,
        lookup_id: Option<String>,
    },
    Other,
}

fn parse_tree_line_fast(bytes: &[u8]) -> Option<TreeLineEvent> {
    let raw = parse_raw_scan_line(bytes)?;
    if raw.kind.as_deref() == Some("label") {
        let target_id = raw.target_id?;
        return Some(TreeLineEvent::Label {
            target_id,
            label: raw.label,
            timestamp: raw.timestamp,
        });
    }
    if raw.kind.as_deref() != Some("message") || !raw.message_present {
        return Some(TreeLineEvent::Other);
    }
    let role = raw
        .message
        .as_ref()
        .and_then(|message| message.role.as_deref())
        .unwrap_or_default();
    let content = raw.message.as_ref().and_then(|message| message.content);
    let body = if role == "system" {
        String::new()
    } else {
        match content {
            Some(range) => extract_tree_content(bytes, range)?,
            None => String::new(),
        }
    };
    let kind = match role {
        "system" => TreeRowKind::System,
        "user" => TreeRowKind::User,
        "assistant" => TreeRowKind::Assistant,
        _other => TreeRowKind::Other,
    };
    let lookup_id = raw.id.clone();
    Some(TreeLineEvent::Message {
        row: TreeRow {
            kind,
            label: None,
            label_time: None,
            parent_id: raw.parent_id,
            id: raw.id.unwrap_or_default(),
            text: body,
        },
        lookup_id,
    })
}

fn tree_line_from_value(record: serde_json::Value) -> Option<TreeLineEvent> {
    match record.get("type").and_then(|v| v.as_str()) {
        Some("label") => {
            let target_id = record.get("targetId")?.as_str()?.to_string();
            let label = record
                .get("label")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            let timestamp = record
                .get("timestamp")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            Some(TreeLineEvent::Label {
                target_id,
                label,
                timestamp,
            })
        }
        Some("message") => {
            let message = record.get("message")?;
            let role = message
                .get("role")
                .and_then(|v| v.as_str())
                .unwrap_or_default();
            let text_of = |content: &serde_json::Value| -> String {
                if let Some(s) = content.as_str() {
                    return first_line_trimmed(s);
                }
                let Some(blocks) = content.as_array() else {
                    return String::new();
                };
                for block in blocks {
                    if block.get("type").and_then(|v| v.as_str()) == Some("text") {
                        if let Some(s) = block.get("text").and_then(|v| v.as_str()) {
                            return first_line_trimmed(s);
                        }
                    }
                }
                String::new()
            };
            let (kind, body) = match role {
                "system" => (TreeRowKind::System, String::new()),
                "user" => (
                    TreeRowKind::User,
                    message.get("content").map(text_of).unwrap_or_default(),
                ),
                "assistant" => (
                    TreeRowKind::Assistant,
                    message.get("content").map(text_of).unwrap_or_default(),
                ),
                _other => (
                    TreeRowKind::Other,
                    message.get("content").map(text_of).unwrap_or_default(),
                ),
            };
            let lookup_id = record
                .get("id")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            Some(TreeLineEvent::Message {
                row: TreeRow {
                    kind,
                    label: None,
                    label_time: None,
                    parent_id: record
                        .get("parentId")
                        .and_then(|v| v.as_str())
                        .map(str::to_string),
                    id: record
                        .get("id")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_string(),
                    text: body,
                },
                lookup_id,
            })
        }
        _other => Some(TreeLineEvent::Other),
    }
}

/// 从会话文件里读出 `/tree` 的行（只取 message 条目）。
///
/// 顺序 = 文件里的追加顺序（ref 按 entry 链从旧到新渲染）。
///
/// # Errors
/// 文件读不了时返回错误描述；坏行跳过。
pub fn tree_rows_from_session(path: &std::path::Path) -> Result<Vec<TreeRow>, String> {
    use std::io::BufRead as _;
    let file = std::fs::File::open(path)
        .map_err(|error| format!("读取 {} 失败：{error}", path.display()))?;
    let mut reader = std::io::BufReader::new(file);
    let mut line_bytes = Vec::new();
    let mut labels: std::collections::BTreeMap<String, (Option<String>, Option<String>)> =
        std::collections::BTreeMap::new();
    let mut pending: Vec<(TreeRow, Option<String>)> = Vec::new();
    let mut first_line = true;
    loop {
        line_bytes.clear();
        let read = reader
            .read_until(b'\n', &mut line_bytes)
            .map_err(|error| format!("读取 {} 失败：{error}", path.display()))?;
        if read == 0 {
            break;
        }
        let mut bytes: &[u8] = &line_bytes;
        if first_line {
            first_line = false;
            if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
                bytes = rest;
            }
        }
        if line_is_blank(bytes) {
            continue;
        }
        let event = parse_tree_line_fast(bytes).or_else(|| {
            serde_json::from_slice::<serde_json::Value>(bytes)
                .ok()
                .and_then(tree_line_from_value)
        });
        let Some(event) = event else {
            continue;
        };
        match event {
            TreeLineEvent::Label {
                target_id,
                label,
                timestamp,
            } => {
                let stamp = timestamp.map(|stamp| {
                    let now_ms = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map_or(0, |duration| duration.as_millis());
                    format_label_timestamp(&stamp, local_utc_offset_minutes(), now_ms)
                });
                labels.insert(target_id, (label, stamp));
            }
            TreeLineEvent::Message { row, lookup_id } => {
                pending.push((row, lookup_id));
            }
            TreeLineEvent::Other => {}
        }
    }
    let mut rows = Vec::with_capacity(pending.len());
    for (mut row, lookup_id) in pending {
        if let Some((label, stamp)) = lookup_id.as_deref().and_then(|id| labels.get(id)) {
            row.label = label.clone();
            row.label_time = stamp.clone();
        }
        rows.push(row);
    }
    Ok(rows)
}
#[cfg(test)]
mod tree_tests {
    use super::{tree_rows_from_session, TreeRow, TreeRowKind, TreeSelector};

    /// T41 golden：空态首屏（标题前 3 空格、帮助两行、搜索行、**头部底边框**、`No entries found` / `(0/0)`）。
    #[test]
    fn empty_state_matches_t41() {
        let lines = TreeSelector::new(Vec::new()).lines(100);
        println!("{lines:#?}");
        assert_eq!(lines[1], "  ↑/↓ move · ←/→ page · ctrl+←/→ branch · ctrl+x copy · shift+l label · shift+t label time");
        assert_eq!(
            lines[2],
            "  filters ctrl+d/t/u/l/a · cycle ctrl+o/shift+ctrl+o"
        );
        assert_eq!(lines[3], "  Type to search:");
        assert!(
            lines[4].starts_with('─'),
            "第 5 行应是头部底边框：{lines:#?}"
        );
        assert_eq!(lines[5], "");
        assert_eq!(lines[6], "  No entries found");
        assert_eq!(lines[7], "  (0/0)");
    }

    /// T43 golden：三行树（system/user/assistant），选中最后一行，计数 `(3/3)`。
    #[test]
    fn rows_match_t43() {
        let selector = TreeSelector::new(vec![
            TreeRow {
                kind: TreeRowKind::System,
                text: String::new(),
                label: None,
                id: String::new(),
                label_time: None,
                parent_id: None,
            },
            TreeRow {
                kind: TreeRowKind::User,
                text: "say hi".to_string(),
                label: None,
                id: String::new(),
                label_time: None,
                parent_id: None,
            },
            TreeRow {
                kind: TreeRowKind::Assistant,
                text: "Hello world".to_string(),
                label: None,
                id: String::new(),
                label_time: None,
                parent_id: None,
            },
        ]);
        let lines = selector.lines(100);
        assert!(lines.iter().any(|l| l == "  • [system]"), "{lines:#?}");
        assert!(lines.iter().any(|l| l == "  • user: say hi"), "{lines:#?}");
        assert!(
            lines.iter().any(|l| l == "› • assistant: Hello world"),
            "选中行应有 `› ` 前缀：{lines:#?}"
        );
        assert!(lines.iter().any(|l| l == "  (3/3)"), "{lines:#?}");
    }

    /// 从会话文件读行：只取 message，system 不带正文，坏行跳过。
    #[test]
    fn rows_from_session_file() {
        let dir = std::env::temp_dir().join(format!("pi-rs-tree-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("建目录");
        let path = dir.join("s.jsonl");
        std::fs::write(
            &path,
            [
                r#"{"type":"session","version":3,"id":"x"}"#,
                "不是 JSON",
                r#"{"type":"message","id":"1","message":{"role":"system","content":""}}"#,
                r#"{"type":"message","id":"2","message":{"role":"user","content":"say hi"}}"#,
                r#"{"type":"message","id":"3","message":{"role":"assistant","content":[{"type":"text","text":"Hello\nworld"}]}}"#,
            ]
            .join("\n")
                + "\n",
        )
        .expect("写文件");
        let rows = tree_rows_from_session(&path).expect("可读");
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].kind, TreeRowKind::System);
        assert_eq!(rows[1].text, "say hi");
        assert_eq!(rows[2].text, "Hello", "只取第一行文本");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod tree_filter_tests {
    use super::{TreeFilterMode, TreeRow, TreeRowKind, TreeSelector};

    fn selector() -> TreeSelector {
        TreeSelector::new(vec![
            TreeRow {
                kind: TreeRowKind::System,
                text: String::new(),
                label: None,
                id: String::new(),
                label_time: None,
                parent_id: None,
            },
            TreeRow {
                kind: TreeRowKind::User,
                text: "say hi".to_string(),
                label: None,
                id: String::new(),
                label_time: None,
                parent_id: None,
            },
            TreeRow {
                kind: TreeRowKind::Assistant,
                text: "Hello world".to_string(),
                label: None,
                id: String::new(),
                label_time: None,
                parent_id: None,
            },
        ])
    }

    /// T44 golden：`ctrl+o` 一次 ⇒ `default → no-tools`，计数行追加 ` [no-tools]`。
    #[test]
    fn cycle_filter_appends_status_label() {
        let mut sel = selector();
        assert_eq!(sel.filter_mode, TreeFilterMode::Default);
        assert!(
            sel.lines(100).iter().any(|l| l == "  (3/3)"),
            "默认模式下无状态标签"
        );
        sel.cycle_filter();
        assert_eq!(sel.filter_mode, TreeFilterMode::NoTools);
        assert!(
            sel.lines(100).iter().any(|l| l == "  (3/3) [no-tools]"),
            "{:#?}",
            sel.lines(100)
        );
        // 再循环三次回到 default（no-tools → user-only → labeled-only → all → default）
        for expected in [
            TreeFilterMode::UserOnly,
            TreeFilterMode::LabeledOnly,
            TreeFilterMode::All,
            TreeFilterMode::Default,
        ] {
            sel.cycle_filter();
            assert_eq!(sel.filter_mode, expected);
        }
    }

    /// `user-only` 只留用户消息；`labeled-only` 恒空（本项目无 label）。
    #[test]
    fn filters_narrow_rows() {
        let mut sel = selector();
        sel.filter_mode = TreeFilterMode::UserOnly;
        assert_eq!(sel.visible_indices(), vec![1]);
        let lines = sel.lines(100);
        assert!(lines.iter().any(|l| l == "  (1/1) [user]"), "{lines:#?}");

        sel.filter_mode = TreeFilterMode::LabeledOnly;
        assert!(sel.visible_indices().is_empty());
        let lines = sel.lines(100);
        assert!(
            lines.iter().any(|l| l == "  No entries found"),
            "{lines:#?}"
        );
        assert!(lines.iter().any(|l| l == "  (0/0) [labeled]"), "{lines:#?}");
    }

    /// 上移把光标放到上一行（T44 `after-up` 帧的形态）。
    #[test]
    fn move_up_selects_previous_row() {
        let mut sel = selector();
        assert_eq!(sel.selected, 2, "打开时选中末行");
        sel.move_up();
        assert_eq!(sel.selected, 1);
        let lines = sel.lines(100);
        assert!(lines.iter().any(|l| l == "› • user: say hi"), "{lines:#?}");
        assert!(lines.iter().any(|l| l == "  (2/3)"), "{lines:#?}");
    }
}

/// `/tree` 里选中**非当前叶子**后弹出的 "Summarize branch?" 选择器（P7-7e e4a）。
///
/// ref `interactive-mode.ts:5426-5445`：`showExtensionSelector("Summarize branch?", ["No summary",
/// "Summarize", "Summarize with custom prompt"])`；T45 golden 的形态：
/// 空行 / ` Summarize branch?` / 空行 / 三个选项（选中项 ` → ` 前缀）/ 空行 /
/// ` ↑↓ navigate  enter select  escape/ctrl+c cancel`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SummarizeSelector {
    /// 选中下标（0 = `No summary`）。
    pub selected: usize,
    /// 第三项（`Summarize with custom prompt`）打开后的输入文本；`None` = 未进入输入态。
    pub custom: Option<String>,
}

impl SummarizeSelector {
    /// 三个固定选项（顺序见 ref 调用点）。
    pub const OPTIONS: [&'static str; 3] =
        ["No summary", "Summarize", "Summarize with custom prompt"];

    /// 新建（默认选中 `No summary`）。
    #[must_use]
    pub fn new() -> Self {
        Self {
            selected: 0,
            custom: None,
        }
    }

    /// 上移（环绕）。
    pub fn move_up(&mut self) {
        self.selected = if self.selected == 0 {
            Self::OPTIONS.len() - 1
        } else {
            self.selected - 1
        };
    }

    /// 下移（环绕）。
    pub fn move_down(&mut self) {
        self.selected = (self.selected + 1) % Self::OPTIONS.len();
    }

    /// 当前选项文本。
    #[must_use]
    pub fn picked(&self) -> &'static str {
        Self::OPTIONS[self.selected]
    }

    /// 进入"自定义指令"输入态（选中第三项并回车时）。
    pub fn enter_custom(&mut self) {
        self.custom = Some(String::new());
    }

    /// 退出"自定义指令"输入态（Esc）。
    pub fn exit_custom(&mut self) {
        self.custom = None;
    }

    /// 自定义输入：追加字符。
    pub fn custom_push(&mut self, ch: char) {
        if let Some(text) = self.custom.as_mut() {
            text.push(ch);
        }
    }

    /// 自定义输入：换行（`shift+enter`/`ctrl+j`）。
    pub fn custom_newline(&mut self) {
        if let Some(text) = self.custom.as_mut() {
            text.push('\n');
        }
    }

    /// 自定义输入：退格。
    pub fn custom_pop(&mut self) {
        if let Some(text) = self.custom.as_mut() {
            text.pop();
        }
    }

    /// 面板行（**不含**上下边框）。
    #[must_use]
    pub fn lines(&self) -> Vec<String> {
        if let Some(text) = self.custom.as_ref() {
            // ref `interactive-mode.ts:5447-5449`：`showExtensionEditor("Custom summarization instructions")`，
            // T66 golden 的形态：空行 / 标题 / 空行 / 上边框 / 输入 / 下边框 / 提示 / 空行。
            let mut lines = vec![
                String::new(),
                " Custom summarization instructions".to_string(),
                String::new(),
                "────────────────────────────────────────────────────────────────────────────────────────────────────".to_string(),
            ];
            if text.is_empty() {
                lines.push(String::new());
            } else {
                for line in text.split('\n') {
                    lines.push(line.to_string());
                }
            }
            lines.push("────────────────────────────────────────────────────────────────────────────────────────────────────".to_string());
            // T66 golden：输入框下边框与提示行之间还有**一个空行**。
            lines.push(String::new());
            lines.push(
                " enter submit  shift+enter/ctrl+j newline  escape/ctrl+c cancel  ctrl+g external editor".to_string(),
            );
            lines.push(String::new());
            return lines;
        }
        let mut lines = vec![
            String::new(),
            " Summarize branch?".to_string(),
            String::new(),
        ];
        for (index, option) in Self::OPTIONS.iter().enumerate() {
            let prefix = if index == self.selected {
                " → "
            } else {
                "   "
            };
            lines.push(format!("{prefix}{option}"));
        }
        lines.push(String::new());
        lines.push(" ↑↓ navigate  enter select  escape/ctrl+c cancel".to_string());
        // golden 实测：提示行之后还有**一个空行**才到底边框。
        lines.push(String::new());
        lines
    }
}

impl Default for SummarizeSelector {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod summarize_tests {
    use super::SummarizeSelector;

    /// T45 golden（prompt 一帧）：`Summarize branch?` + 三选项 + 提示行逐字节对齐。
    #[test]
    fn lines_match_t45_prompt() {
        let expected = [
            "",
            " Summarize branch?",
            "",
            " → No summary",
            "   Summarize",
            "   Summarize with custom prompt",
            "",
            " ↑↓ navigate  enter select  escape/ctrl+c cancel",
            "",
        ];
        assert_eq!(SummarizeSelector::new().lines(), expected);
    }

    /// 默认选中 `No summary`；上下移动环绕。
    #[test]
    fn selection_wraps() {
        let mut sel = SummarizeSelector::new();
        assert_eq!(sel.picked(), "No summary");
        sel.move_up();
        assert_eq!(sel.picked(), "Summarize with custom prompt");
        sel.move_down();
        assert_eq!(sel.picked(), "No summary");
        assert!(
            sel.lines().iter().any(|l| l == " → No summary"),
            "{:?}",
            sel.lines()
        );
    }
}

/// `/tree` 里 `shift+l` 打开的标签输入（P7-7e：ref `tree-selector.ts:1279-1311` 的 `LabelInput`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LabelInput {
    /// 已输入的标签文本。
    pub text: String,
}

impl LabelInput {
    /// 新建（空串 = 删除标签）。
    #[must_use]
    pub fn new() -> Self {
        Self {
            text: String::new(),
        }
    }

    /// 追加字符。
    pub fn push(&mut self, ch: char) {
        self.text.push(ch);
    }

    /// 删除末字符。
    pub fn pop(&mut self) {
        self.text.pop();
    }

    /// 面板行：**保留树头部块**（标题/帮助/搜索行/边框），只把列表区换成标签输入
    /// （T49 golden：头部 6 行不变，之后是 `  Label (empty to remove):` / `  >` / 提示行）。
    #[must_use]
    pub fn lines(&self, width: usize) -> Vec<String> {
        let mut lines = tree_header_lines(width);
        lines.push("  Label (empty to remove):".to_string());
        lines.push(if self.text.is_empty() {
            "  >".to_string()
        } else {
            format!("  > {}", self.text)
        });
        lines.push("  enter save  escape/ctrl+c cancel".to_string());
        // golden：提示行之后还有一个空行才到底边框。
        lines.push(String::new());
        lines
    }
}

impl Default for LabelInput {
    fn default() -> Self {
        Self::new()
    }
}

/// 给树行加上标签前缀（ref `tree-selector.ts` 的行渲染：`[label] user: …`）。
#[must_use]
pub fn tree_row_with_label(row: &TreeRow, label: Option<&str>) -> String {
    let body = match row.kind {
        TreeRowKind::System => "[system]".to_string(),
        TreeRowKind::User => format!("user: {}", row.text),
        TreeRowKind::Assistant => format!("assistant: {}", row.text),
        TreeRowKind::Other => format!("tool: {}", row.text),
    };
    match label {
        Some(text) if !text.is_empty() => format!("[{text}] {body}"),
        Some(_) | None => body,
    }
}

#[cfg(test)]
mod label_tests {
    use super::{tree_row_with_label, LabelInput, TreeRow, TreeRowKind};

    /// T49 golden（输入态）：保留树头部块，其后是标签输入三行。
    #[test]
    fn lines_match_t49_label_input() {
        let lines = LabelInput::new().lines(120);
        assert_eq!(lines[0], "   Session Tree");
        let tail = &lines[lines.len() - 4..];
        assert_eq!(tail[0], "  Label (empty to remove):");
        assert_eq!(tail[1], "  >");
        assert_eq!(tail[2], "  enter save  escape/ctrl+c cancel");
        assert_eq!(tail[3], "");
        assert!(lines.iter().any(|l| l == "  Type to search:"), "{lines:#?}");
        let mut input = LabelInput::new();
        input.push('x');
        let typed = input.lines(120);
        assert_eq!(typed[typed.len() - 3], "  > x");
        assert_eq!(typed[typed.len() - 2], "  enter save  escape/ctrl+c cancel");
        assert_eq!(typed[typed.len() - 1], "");
    }

    /// 有标签时行前缀是 `[label] `（golden 里是 `[label] user: say hi`）。
    #[test]
    fn row_prefix_carries_label() {
        let row = TreeRow {
            kind: TreeRowKind::User,
            text: "say hi".to_string(),
            label: None,
            id: String::new(),
            label_time: None,
            parent_id: None,
        };
        assert_eq!(
            tree_row_with_label(&row, Some("mylabel")),
            "[mylabel] user: say hi"
        );
        assert_eq!(tree_row_with_label(&row, None), "user: say hi");
        assert_eq!(tree_row_with_label(&row, Some("")), "user: say hi");
    }
}

#[cfg(test)]
mod label_time_tests {
    use super::{format_label_timestamp, parse_rfc3339_ms, TreeRow, TreeRowKind, TreeSelector};

    /// `format_label_timestamp` 三档（ref `tree-selector.ts:862-884`）：
    /// 同日 `HH:MM` / 同年 `M/D HH:MM` / 跨年 `YY/M/D HH:MM`，时间按**本地时区**。
    #[test]
    fn formats_three_tiers() {
        // 2026-10-24 12:46 本地（UTC+8）
        let now = parse_rfc3339_ms("2026-10-24T04:46:00.000Z").expect("now");
        assert_eq!(
            format_label_timestamp("2026-10-24T04:46:11.000Z", 480, now),
            "12:46"
        );
        assert_eq!(
            format_label_timestamp("2026-10-02T04:46:00.000Z", 480, now),
            "10/2 12:46"
        );
        // 本地时间已跨到 2026-01-01，但年份与 now 相同 ⇒ 仍走"同年"档
        assert_eq!(
            format_label_timestamp("2025-12-31T16:30:00.000Z", 480, now),
            "1/1 00:30"
        );
        // 真正跨年（2024 年）⇒ 三段式
        assert_eq!(
            format_label_timestamp("2024-06-01T02:05:00.000Z", 480, now),
            "24/6/1 10:05"
        );
        assert_eq!(format_label_timestamp("坏时间", 480, now), "");
        // 同一时刻在 UTC 下显示不同：说明偏移确实生效
        assert_eq!(
            format_label_timestamp("2026-10-24T04:46:11.000Z", 0, now),
            "04:46"
        );
    }

    /// `shift+t` 打开后：行里插入 `HH:MM `，计数行追加 ` [+label time]`。
    #[test]
    fn toggle_inserts_timestamp_and_flag() {
        let mut selector = TreeSelector::new(vec![TreeRow {
            kind: TreeRowKind::User,
            text: "say hi".to_string(),
            label: Some("mylabel".to_string()),
            id: "m1".to_string(),
            label_time: Some("05:46".to_string()),
            parent_id: None,
        }]);
        assert!(
            selector
                .lines(100)
                .iter()
                .any(|l| l == "› • [mylabel] user: say hi"),
            "{:#?}",
            selector.lines(100)
        );
        selector.toggle_label_timestamps();
        let lines = selector.lines(100);
        assert!(
            lines
                .iter()
                .any(|l| l == "› • [mylabel] 05:46 user: say hi"),
            "{lines:#?}"
        );
        assert!(
            lines.iter().any(|l| l == "  (1/1) [+label time]"),
            "{lines:#?}"
        );
    }
}

#[cfg(test)]
mod p78a_offset_panic_tests {
    use super::parse_utc_offset_compact;

    /// C 阶段：`date +%z` 输出若含多字节字符（例如被本地化/替换），旧实现按**字节**切片
    /// `digits[..2]` 会 panic（`end byte index 2 is not a char boundary`）。
    #[test]
    fn multibyte_offset_does_not_panic() {
        assert_eq!(parse_utc_offset_compact("+0±0"), None);
        assert_eq!(parse_utc_offset_compact("+±00"), None);
        assert_eq!(parse_utc_offset_compact("±0800"), None);
        assert_eq!(parse_utc_offset_compact("＋0800"), None);
    }

    /// 正常形态与边界。
    #[test]
    fn plain_offsets_parse() {
        assert_eq!(parse_utc_offset_compact("+0800"), Some(480));
        assert_eq!(parse_utc_offset_compact("-0430"), Some(-270));
        assert_eq!(parse_utc_offset_compact("+0000"), Some(0));
        assert_eq!(parse_utc_offset_compact("+08"), None);
        assert_eq!(parse_utc_offset_compact(""), None);
        assert_eq!(parse_utc_offset_compact("+ab00"), None);
    }
}

#[cfg(test)]
mod p79_limits_tests {
    use super::{format_label_timestamp, ResumeSelector, SessionRow};

    fn row(name: Option<&str>, index: usize) -> SessionRow {
        SessionRow {
            id: "sess".to_string(),
            path: std::path::PathBuf::from(format!("/tmp/s{index}.jsonl")),
            name: name.map(str::to_string),
            summary: Some(format!("摘要 {index}")),
            cwd: "/tmp/work".to_string(),
            all_messages_text: String::new(),
            message_count: index,
            modified_ms: 1_700_000_000_000 + index as u128,
        }
    }

    /// ref `session-selector.ts:459-470`：`ctrl+n` 打开 `Name: Named` 后**只列有名字的会话**，
    /// 且行文本优先显示名字（P7-7 的 T67 已对拍；这里补过滤逻辑与空态文案的单测）。
    #[test]
    fn named_filter_keeps_only_named_sessions() {
        let mut selector = ResumeSelector::new();
        selector.sessions = vec![row(Some("有名字"), 1), row(None, 2), row(Some("另一个"), 3)];
        selector.current_cwd = "/tmp/work".to_string();
        selector.home = "/tmp".to_string();
        assert_eq!(selector.visible_indices().len(), 3, "默认不过滤");

        selector.toggle_named();
        assert_eq!(selector.visible_indices(), vec![0, 2], "只保留有名字的会话");
        let lines = selector.lines(100);
        let joined = lines.join("\n");
        assert!(joined.contains("Name: Named"), "标签应变成 Named：{joined}");
        assert!(joined.contains("有名字"), "行文本应优先显示名字");

        // 全都没有名字时走 ref 的空态文案（T54 golden）。
        let mut empty = ResumeSelector::new();
        empty.sessions = vec![row(None, 1)];
        empty.current_cwd = "/tmp/work".to_string();
        empty.home = "/tmp".to_string();
        empty.toggle_named();
        let text = empty.lines(100).join("\n");
        assert!(
            text.contains("No named sessions in current folder"),
            "空态文案不对：{text}"
        );
    }

    /// 标签时间戳的三档格式在**固定时区**下稳定（跨日/跨年边界，`TZ` 由 `date +%z` 反映）。
    #[test]
    fn label_timestamp_formats_are_stable_under_fixed_offset() {
        let base = 1_767_225_600_000_u128; // 2026-01-01T00:00:00Z
        let same_day = format_label_timestamp("2026-01-01T03:04:05.000Z", 480, base);
        assert_eq!(same_day, "11:04", "同日档应为 HH:MM");
        let same_year = format_label_timestamp("2026-03-05T01:00:00.000Z", 480, base);
        assert_eq!(same_year, "3/5 09:00", "同年档应为 M/D HH:MM");
        // 本地时间跨年（base 的本地日期是 2026-01-01，这条是 2025-11-20）⇒ 走跨年档。
        let other_year = format_label_timestamp("2025-11-20T00:00:00.000Z", 480, base);
        assert_eq!(other_year, "25/11/20 08:00", "跨年档应为 YY/M/D HH:MM");
    }
}

/// `/trust` 面板（ref `trust-selector.ts` 的简化转写）。
///
/// 与 ref 一致的：选项顺序来自 `pi_core::trust::project_trust_options`、标题 `Project trust`、
/// 显示 cwd 与 `Saved decision:`/`Current session:`、选中项 `→ `、已保存项 `✓ `、
/// `↑↓ navigate · Enter save · Esc cancel`、`k`/`j` 也能上下。
///
/// **不做**：ref 的 `formatDecision` 把 "inherited from" 细节写出，这里同样写
/// （`Saved decision: trusted (inherited from /parent)`）。
#[derive(Debug, Clone)]
pub struct TrustSelector {
    /// 工作目录（显示用原样）。
    pub cwd: String,
    /// 可选项（顺序即 ref 的顺序）。
    pub options: Vec<pi_core::trust::TrustOption>,
    /// 选中下标。
    pub selected: usize,
    /// 已保存决定（路径 + 取值），用于 `Saved decision:` 行与 `✓ ` 标记。
    pub saved: Option<(String, bool)>,
    /// 当前会话是否受信任（`Current session:` 行）。
    pub session_trusted: bool,
}

impl TrustSelector {
    /// 由 cwd / 已保存决定 / 会话状态构造。
    ///
    /// 默认选中"与已保存决定匹配"的那一项（ref `:45-48` 的 `findIndex(isSavedOption)`），
    /// 没有则选第一项。
    #[must_use]
    pub fn new(
        cwd: &std::path::Path,
        saved: Option<(String, bool)>,
        session_trusted: bool,
    ) -> Self {
        let options = pi_core::trust::project_trust_options(cwd, false);
        let selected = saved
            .as_ref()
            .and_then(|(path, decision)| {
                options.iter().position(|option| {
                    option.trusted == *decision
                        && option.updates.first().is_some_and(|update| {
                            pi_core::trust::normalize_path(&update.path) == *path
                        })
                })
            })
            .unwrap_or(0);
        Self {
            cwd: cwd.to_string_lossy().to_string(),
            options,
            selected,
            saved,
            session_trusted,
        }
    }

    /// 上移（`k` 也可，ref `:114`）。
    pub fn move_up(&mut self) {
        self.selected = self.selected.saturating_sub(1);
    }

    /// 下移（`j` 也可，ref `:117`）。
    pub fn move_down(&mut self) {
        if self.selected + 1 < self.options.len() {
            self.selected += 1;
        }
    }

    /// 当前选中项。
    #[must_use]
    pub fn selected_option(&self) -> Option<&pi_core::trust::TrustOption> {
        self.options.get(self.selected)
    }

    /// `Saved decision:` 那一行的值（ref `formatDecision`，`:21-30`）。
    #[must_use]
    fn saved_text(&self) -> String {
        let Some((path, decision)) = &self.saved else {
            return "none".to_string();
        };
        let label = if *decision { "trusted" } else { "untrusted" };
        // ref 用 `trustOptions[0].savedPath`（= cwd 本身）判断是否"从父目录继承"。
        let own = self
            .options
            .first()
            .and_then(|option| option.updates.first())
            .map(|update| pi_core::trust::normalize_path(&update.path));
        if own.as_deref() != Some(path.as_str()) {
            format!("{label} (inherited from {path})")
        } else {
            format!("{label} ({path})")
        }
    }

    /// 面板行。
    #[must_use]
    pub fn lines(&self) -> Vec<String> {
        let mut out = vec![
            " Project trust".to_string(),
            format!(" {}", self.cwd),
            String::new(),
            format!(" Saved decision: {}", self.saved_text()),
            format!(
                " Current session: {}",
                if self.session_trusted {
                    "trusted"
                } else {
                    "untrusted"
                }
            ),
            String::new(),
        ];
        for (index, option) in self.options.iter().enumerate() {
            let prefix = if index == self.selected { "→ " } else { "  " };
            let current = self.is_saved_option(option);
            let marker = if current { "✓ " } else { "  " };
            out.push(format!("{prefix}{marker}{}", option.label));
        }
        out.push(String::new());
        out.push(" ↑↓ navigate · Enter save · Esc cancel".to_string());
        out
    }

    /// 该选项是否与已保存决定一致（ref `isSavedOption`，`:98-105`）。
    fn is_saved_option(&self, option: &pi_core::trust::TrustOption) -> bool {
        let Some((path, decision)) = &self.saved else {
            return false;
        };
        option.trusted == *decision
            && option
                .updates
                .first()
                .is_some_and(|update| pi_core::trust::normalize_path(&update.path) == *path)
    }
}

// ---------------------------------------------------------------------------
// `/resume` 搜索（ref `components/session-selector-search.ts`）
// ---------------------------------------------------------------------------

/// 一条搜索 token（ref `ParsedSearchQuery.tokens`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SearchToken {
    /// 模糊匹配（`fuzzyMatch`，字符可跳跃）。
    Fuzzy(String),
    /// 短语精确匹配（引号内，空白归一后做子串匹配）。
    Phrase(String),
}

/// 解析后的查询。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParsedQuery {
    /// 普通分词模式。空 tokens = 匹配全部。
    Tokens(Vec<SearchToken>),
    /// `re:<pattern>` 正则模式（已按 ref 的 `new RegExp(pattern, "i")` 语义做大小写不敏感）。
    Regex(String),
    /// 解析失败（空正则 / 非法正则）⇒ **不匹配任何会话**（ref `:22-24` 的 `error`）。
    Invalid,
}

/// 解析查询串（ref `parseSearchQuery`，`session-selector-search.ts:48-116`）。
///
/// 规则：
/// - 空 ⇒ `Tokens([])`（匹配全部）；
/// - `re:` 前缀 ⇒ 正则模式；空模式或非法模式 ⇒ `Invalid`；
/// - 引号包裹的片段是 `Phrase`，其余按空白切分为 `Fuzzy`；
/// - **引号不配对**时整体退化为按空白切分的 `Fuzzy`（ref `:97-108`）。
#[must_use]
pub fn parse_query(query: &str) -> ParsedQuery {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return ParsedQuery::Tokens(Vec::new());
    }
    if let Some(rest) = trimmed.strip_prefix("re:") {
        let pattern = rest.trim();
        if pattern.is_empty() {
            return ParsedQuery::Invalid;
        }
        // 合法性由调用方在匹配时用 `regex` 判定；这里只做"能否编译"的预检
        // （ref 在 parse 阶段就 try/catch，非法正则直接算 error）。
        return match regex_is_valid(pattern) {
            true => ParsedQuery::Regex(pattern.to_string()),
            false => ParsedQuery::Invalid,
        };
    }
    let mut tokens: Vec<SearchToken> = Vec::new();
    let mut buf = String::new();
    let mut in_quote = false;
    // 把当前 buf 按指定 kind 推入 tokens（空内容忽略）。
    // 之前这里写成"取出 kind 里的空串做判空"，结果**内容永远丢失**、
    // token 全被丢弃（6 项用例里 4 项因此失败）。
    let flush = |tokens: &mut Vec<SearchToken>, buf: &mut String, phrase: bool| {
        let text = buf.trim().to_string();
        buf.clear();
        if text.is_empty() {
            return;
        }
        tokens.push(if phrase {
            SearchToken::Phrase(text)
        } else {
            SearchToken::Fuzzy(text)
        });
    };
    for ch in trimmed.chars() {
        if ch == '"' {
            if in_quote {
                flush(&mut tokens, &mut buf, true);
                in_quote = false;
            } else {
                flush(&mut tokens, &mut buf, false);
                in_quote = true;
            }
            continue;
        }
        if !in_quote && ch.is_whitespace() {
            flush(&mut tokens, &mut buf, false);
            continue;
        }
        buf.push(ch);
    }
    if in_quote {
        // 引号不配对 ⇒ 退化为按空白切分（ref `:97-108`）。
        return ParsedQuery::Tokens(
            trimmed
                .split_whitespace()
                .map(|part| SearchToken::Fuzzy(part.to_string()))
                .collect(),
        );
    }
    flush(&mut tokens, &mut buf, false);
    ParsedQuery::Tokens(tokens)
}

/// 正则是否可编译（ref 在 parse 阶段 `new RegExp(...)` 失败即 error）。
fn regex_is_valid(pattern: &str) -> bool {
    // 只用 `regex` crate 的语法检查；实际匹配见 `match_text`。
    regex::RegexBuilder::new(pattern)
        .case_insensitive(true)
        .build()
        .is_ok()
}

/// 一条会话的**搜索文本**（ref `getSessionSearchText`，`session-selector-search.ts:29-31`）：
/// `id name allMessagesText cwd`。
///
/// 与 ref 一致：`id name allMessagesText cwd`（`session-selector-search.ts:29-31`）。
#[must_use]
pub fn session_search_text(row: &SessionRow) -> String {
    format!(
        "{} {} {} {}",
        row.id,
        row.name.as_deref().unwrap_or_default(),
        row.all_messages_text,
        row.cwd
    )
}

/// 空白归一 + 小写（ref `normalizeWhitespaceLower`，`:26-28`）。
fn normalize_whitespace_lower(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<&str>>()
        .join(" ")
        .to_lowercase()
}

/// 匹配一条会话（ref `matchSession`，`:118-152`）。返回 `Some(score)` 表示命中（越小越好）。
#[must_use]
pub fn match_session_text(text: &str, parsed: &ParsedQuery) -> Option<f64> {
    match parsed {
        ParsedQuery::Invalid => None,
        ParsedQuery::Regex(pattern) => {
            let regex = regex::RegexBuilder::new(pattern)
                .case_insensitive(true)
                .build()
                .ok()?;
            let found = regex.find(text)?;
            // 命中位置越靠前越好（ref `:126` 的 `idx * 0.1`）。
            #[expect(
                clippy::cast_precision_loss,
                reason = "分数/分值使用 f64 与 ref 的 TS number 语义一致，精度足够"
            )]
            Some(found.start() as f64 * 0.1)
        }
        ParsedQuery::Tokens(tokens) => {
            if tokens.is_empty() {
                return Some(0.0);
            }
            let mut total = 0.0_f64;
            let mut normalized: Option<String> = None;
            for token in tokens {
                match token {
                    SearchToken::Phrase(phrase) => {
                        let haystack = normalized
                            .get_or_insert_with(|| normalize_whitespace_lower(text))
                            .clone();
                        let needle = normalize_whitespace_lower(phrase);
                        if needle.is_empty() {
                            continue;
                        }
                        let index = haystack.find(&needle)?;
                        #[expect(
                            clippy::cast_precision_loss,
                            reason = "分数/分值使用 f64 与 ref 的 TS number 语义一致，精度足够"
                        )]
                        {
                            total += index as f64 * 0.1;
                        }
                    }
                    SearchToken::Fuzzy(value) => {
                        let result = pi_tui::fuzzy::fuzzy_match(value, text);
                        if !result.matches {
                            return None;
                        }
                        total += result.score;
                    }
                }
            }
            Some(total)
        }
    }
}

/// 按查询过滤并排序（ref `filterAndSortSessions`，`:156-200`）。
///
/// `recent` 模式只过滤、保持原序；`threaded`（默认）按分数升序、同分保持原序。
/// **`relevance` 模式**（ref 的第三种）在 pi-rs 没有单独入口，按 `threaded` 处理。
#[must_use]
pub fn filter_sessions_by_query(
    rows: &[SessionRow],
    indices: &[usize],
    query: &str,
    sort_recent: bool,
) -> Vec<usize> {
    let parsed = parse_query(query);
    let mut scored: Vec<(f64, usize, usize)> = Vec::new();
    for (order, index) in indices.iter().enumerate() {
        let Some(row) = rows.get(*index) else {
            continue;
        };
        let text = session_search_text(row);
        if let Some(score) = match_session_text(&text, &parsed) {
            scored.push((score, order, *index));
        }
    }
    if sort_recent {
        // 保持原序（ref `:171-178`）。
        scored.sort_by_key(|(_, order, _)| *order);
    } else {
        scored.sort_by(|a, b| {
            a.0.partial_cmp(&b.0)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(a.1.cmp(&b.1))
        });
    }
    scored.into_iter().map(|(_, _, index)| index).collect()
}

#[cfg(test)]
mod resume_search_tests {
    use super::*;

    fn row(id: &str, name: Option<&str>, summary: Option<&str>, cwd: &str) -> SessionRow {
        SessionRow {
            path: std::path::PathBuf::from("/tmp/x.jsonl"),
            id: id.to_string(),
            name: name.map(str::to_string),
            summary: summary.map(str::to_string),
            all_messages_text: String::new(),
            cwd: cwd.to_string(),
            message_count: 1,
            modified_ms: 0,
        }
    }

    #[test]
    fn empty_query_matches_everything() {
        assert_eq!(parse_query(""), ParsedQuery::Tokens(Vec::new()));
        assert_eq!(parse_query("   "), ParsedQuery::Tokens(Vec::new()));
    }

    #[test]
    fn quotes_make_phrases() {
        let parsed = parse_query(r#"foo "node cve" bar"#);
        assert_eq!(
            parsed,
            ParsedQuery::Tokens(vec![
                SearchToken::Fuzzy("foo".to_string()),
                SearchToken::Phrase("node cve".to_string()),
                SearchToken::Fuzzy("bar".to_string()),
            ])
        );
    }

    #[test]
    fn unbalanced_quotes_fall_back_to_plain_tokens() {
        let parsed = parse_query(r#"foo "bar baz"#);
        assert_eq!(
            parsed,
            ParsedQuery::Tokens(vec![
                SearchToken::Fuzzy("foo".to_string()),
                SearchToken::Fuzzy("\"bar".to_string()),
                SearchToken::Fuzzy("baz".to_string()),
            ]),
            "ref `:97-108`：引号不配对时按空白切分"
        );
    }

    #[test]
    fn regex_mode_rejects_empty_and_invalid_patterns() {
        assert_eq!(parse_query("re:"), ParsedQuery::Invalid);
        assert_eq!(parse_query("re:   "), ParsedQuery::Invalid);
        assert_eq!(parse_query("re:["), ParsedQuery::Invalid);
        assert_eq!(
            parse_query("re:foo.*bar"),
            ParsedQuery::Regex("foo.*bar".to_string())
        );
    }

    #[test]
    fn phrase_matching_is_whitespace_and_case_insensitive() {
        let parsed = parse_query(r#""node   CVE""#);
        assert!(
            match_session_text("x node cve y", &parsed).is_some(),
            "短语应做空白归一 + 大小写不敏感（ref `:26-28`）"
        );
        assert!(match_session_text("x node z cve", &parsed).is_none());
    }

    #[test]
    fn fuzzy_tokens_require_all_to_match() {
        let parsed = parse_query("abc xyz");
        assert!(match_session_text("abc xyz", &parsed).is_some());
        assert!(
            match_session_text("abc only", &parsed).is_none(),
            "所有 token 都要命中（ref `:135-151`）"
        );
    }

    #[test]
    fn invalid_query_matches_nothing() {
        assert!(match_session_text("anything", &ParsedQuery::Invalid).is_none());
    }

    /// 搜索文本 = `id name allMessagesText cwd`（ref `session-selector-search.ts:29-31`）。
    ///
    /// **注意**它用的是**全部消息文本**而不是首条摘要：只看 `summary` 会搜不到
    /// 会话中间的内容（此前 pi-rs 就是那样，F61/34 补齐）。
    #[test]
    fn search_text_includes_id_name_all_messages_and_cwd() {
        let mut r = row("01a1", Some("my session"), Some("hello"), "/work/proj");
        r.all_messages_text = "hello middle-content".to_string();
        let text = session_search_text(&r);
        for needle in ["01a1", "my session", "middle-content", "/work/proj"] {
            assert!(text.contains(needle), "搜索文本应含 {needle}：{text}");
        }
    }

    #[test]
    fn filtering_keeps_order_in_recent_mode() {
        let rows = vec![
            row("a", Some("alpha"), None, "/x"),
            row("b", Some("beta"), None, "/x"),
            row("c", Some("alpha too"), None, "/x"),
        ];
        let indices: Vec<usize> = (0..rows.len()).collect();
        let out = filter_sessions_by_query(&rows, &indices, "alpha", true);
        assert_eq!(out, vec![0, 2], "recent 模式只过滤、保持原序");
    }

    #[test]
    fn empty_query_keeps_every_row() {
        let rows = vec![row("a", None, None, "/x"), row("b", None, None, "/y")];
        let indices: Vec<usize> = (0..rows.len()).collect();
        assert_eq!(
            filter_sessions_by_query(&rows, &indices, "", false).len(),
            2
        );
    }
}

#[cfg(test)]
mod resume_visible_search_tests {
    use super::*;

    fn row(name: &str, cwd: &str) -> SessionRow {
        SessionRow {
            path: std::path::PathBuf::from(format!("/tmp/{name}.jsonl")),
            id: "01a1a9a8-0000-7000-8000-0000000000f1".to_string(),
            name: Some(name.to_string()),
            summary: Some("hello".to_string()),
            cwd: cwd.to_string(),
            all_messages_text: String::new(),
            message_count: 1,
            modified_ms: 0,
        }
    }

    /// `visible_indices` 必须应用搜索过滤（否则搜索框形同虚设）。
    #[test]
    fn search_narrows_visible_indices() {
        let mut sel = ResumeSelector::new();
        sel.current_cwd = "/work".to_string();
        sel.filter_cwd = true;
        sel.sessions = vec![row("alpine-notes", "/work"), row("banana-report", "/work")];
        assert_eq!(sel.visible_indices().len(), 2, "无查询时两条都可见");
        // 注意：**模糊匹配允许跨字段跳跃**（ref 的 `fuzzyMatch` 语义），
        // 查询 `al` 会在 `banana-report` 的 `01a...` 与 `hello`/`/work` 里按顺序
        // 找到 `a`、`l` 而同样命中。因此用更长的、只属于一方的词。
        for ch in "alpine".chars() {
            sel.push_search(ch);
        }
        let visible = sel.visible_indices();
        assert_eq!(
            visible.len(),
            1,
            "`alpine` 只应命中 alpine-notes：{visible:?}"
        );
        assert_eq!(visible[0], 0);
        assert_eq!(sel.search, "alpine");
    }

    /// 退格后恢复。
    #[test]
    fn backspace_widens_the_result_set() {
        let mut sel = ResumeSelector::new();
        sel.current_cwd = "/work".to_string();
        sel.filter_cwd = true;
        sel.sessions = vec![row("alpine-notes", "/work"), row("banana-report", "/work")];
        for ch in "alpine".chars() {
            sel.push_search(ch);
        }
        assert_eq!(sel.visible_indices().len(), 1);
        while sel.pop_search() {}
        assert_eq!(sel.visible_indices().len(), 2, "清空搜索后应恢复两条");
    }
}

#[cfg(test)]
mod resume_all_messages_tests {
    use super::*;

    /// `scan_sessions` 必须累积**全部** user/assistant 消息文本（ref
    /// `session-manager.ts:876` 的 `allMessagesText`），否则 `/resume` 搜索
    /// 只能命中首条消息与名字、搜不到会话中间的内容。
    #[test]
    fn scan_accumulates_all_message_text_for_search() {
        let tmp = tempfile::tempdir().expect("临时目录");
        let path = tmp.path().join("s.jsonl");
        let lines = [
            serde_json::json!({
                "type": "session", "version": 3, "id": "01a1",
                "timestamp": "2026-01-01T00:00:00.000Z", "cwd": "/work"
            }),
            serde_json::json!({
                "type": "message", "id": "u1", "parentId": null,
                "timestamp": "2026-01-01T00:00:01.000Z",
                "message": {"role": "user",
                            "content": [{"type": "text", "text": "first-question"}],
                            "timestamp": "2026-01-01T00:00:01.000Z"}
            }),
            serde_json::json!({
                "type": "message", "id": "a1", "parentId": "u1",
                "timestamp": "2026-01-01T00:00:02.000Z",
                "message": {"role": "assistant",
                            "content": [{"type": "text", "text": "middle-answer"}],
                            "api": "openai-completions", "provider": "p", "model": "m",
                            "usage": {"input": 1, "output": 1, "cacheRead": 0, "cacheWrite": 0,
                                      "cost": {"input": 0.0, "output": 0.0, "cacheRead": 0.0,
                                               "cacheWrite": 0.0, "total": 0.0}},
                            "stopReason": "stop"}
            }),
        ];
        let text = lines
            .iter()
            .map(|line| serde_json::to_string(line).expect("序列化"))
            .collect::<Vec<String>>()
            .join("\n");
        std::fs::write(&path, format!("{text}\n")).expect("写会话");

        let rows = scan_sessions(tmp.path());
        assert_eq!(rows.len(), 1, "应扫出一份会话：{rows:?}");
        let all = &rows[0].all_messages_text;
        assert!(
            all.contains("first-question"),
            "累加文本应含首条用户消息：{all:?}"
        );
        assert!(
            all.contains("middle-answer"),
            "累加文本应含**后续**助手消息（这正是 summary 覆盖不到的部分）：{all:?}"
        );
    }
}

#[cfg(test)]
mod f167_tests {
    use super::{scan_all_sessions, scan_sessions};

    /// `/resume` 的 `All` 作用域要能列出**所有项目分区**的会话
    /// （ref `session-manager.ts:1935-1960` 的 `listAll`：遍历 `<sessionsDir>` 下每个子目录）。
    ///
    /// 此前 `All` 只是把过滤条件放开，数据仍然只有当前分区那一份，
    /// 所以按 Tab 切到 `All` 看不到别的项目下的会话（真机反馈）。
    #[test]
    fn scan_all_sessions_walks_every_project_partition() {
        let root = tempfile::tempdir().expect("root");
        for (partition, cwd, id) in [
            ("--proj-a--", "/work/a", "s1"),
            ("--proj-b--", "/work/b", "s2"),
        ] {
            let dir = root.path().join(partition);
            std::fs::create_dir_all(&dir).expect("建分区");
            let line = format!(
                "{{\"type\":\"session\",\"version\":3,\"id\":\"{id}\",\"timestamp\":\"2026-01-01T00:00:00.000Z\",\"cwd\":\"{cwd}\"}}"
            );
            std::fs::write(dir.join(format!("{id}.jsonl")), format!("{line}\n")).expect("写会话");
        }

        let rows = scan_all_sessions(root.path());
        let ids: Vec<String> = rows.iter().map(|row| row.id.clone()).collect();
        assert!(
            ids.contains(&"s1".to_string()),
            "缺少 proj-a 的会话：{ids:?}"
        );
        assert!(
            ids.contains(&"s2".to_string()),
            "缺少 proj-b 的会话：{ids:?}"
        );
        assert_eq!(rows.len(), 2, "两个分区各一条：{ids:?}");
    }

    /// 按 Tab 切到 `All` 后，**别的分区**的会话必须出现在可见列表里。
    #[test]
    fn toggle_scope_loads_sessions_from_other_partitions() {
        let root = tempfile::tempdir().expect("root");
        let mine = root.path().join("--proj-a--");
        let other = root.path().join("--proj-b--");
        std::fs::create_dir_all(&mine).expect("a");
        std::fs::create_dir_all(&other).expect("b");
        std::fs::write(
            mine.join("s1.jsonl"),
            "{\"type\":\"session\",\"version\":3,\"id\":\"s1\",\"timestamp\":\"2026-01-02T00:00:00.000Z\",\"cwd\":\"/work/a\"}\n",
        )
        .expect("写 s1");
        std::fs::write(
            other.join("s2.jsonl"),
            "{\"type\":\"session\",\"version\":3,\"id\":\"s2\",\"timestamp\":\"2026-01-01T00:00:00.000Z\",\"cwd\":\"/work/b\"}\n",
        )
        .expect("写 s2");

        let mut selector = super::ResumeSelector::new();
        selector.sessions = scan_sessions(&mine);
        selector.sessions_root = root.path().to_path_buf();
        selector.current_cwd = "/work/a".to_string();
        assert_eq!(selector.visible_indices().len(), 1, "Current 只看到本分区");

        selector.toggle_scope();
        super::tests::drain_all_scan(&mut selector);
        let visible: Vec<String> = selector
            .visible_indices()
            .iter()
            .map(|index| selector.sessions[*index].id.clone())
            .collect();
        assert!(
            visible.contains(&"s2".to_string()),
            "All 应能看到别的分区的会话：{visible:?}"
        );
        assert!(visible.contains(&"s1".to_string()), "{visible:?}");
    }
}

#[cfg(test)]
mod f183_tests {
    use super::{scan_all_sessions, ResumeSelector};

    /// `sessions_root` 决定 Tab 切到 `All` 时扫哪里。
    ///
    /// 两种情形分开：默认分区取**父目录**（各项目分区都在那里），
    /// 自定义目录就用它**本身**（不再按项目分子目录）。
    /// 此前写死 `<agentDir>/sessions`，`PI_CODING_AGENT_SESSION_DIR` 指到别处时
    /// 那个根不存在 ⇒ 按 Tab 什么都看不到（真机反馈）。
    #[test]
    fn all_scope_reads_from_the_configured_root() {
        let root = tempfile::tempdir().expect("root");
        let custom = root.path().join("custom-sessions");
        let partition = custom.join("--proj-x--");
        std::fs::create_dir_all(&partition).expect("建分区");
        std::fs::write(
            partition.join("x1.jsonl"),
            "{\"type\":\"session\",\"version\":3,\"id\":\"x1\",\"timestamp\":\"2026-02-01T00:00:00.000Z\",\"cwd\":\"/work/x\"}\n",
        )
        .expect("写会话");

        let rows = scan_all_sessions(&custom);
        assert_eq!(rows.len(), 1, "自定义目录下应按子目录扫到 1 条");
        assert_eq!(rows[0].id, "x1");

        // 切到 All 后必须可见。
        let mut selector = ResumeSelector::new();
        selector.sessions_root = custom.clone();
        selector.current_cwd = "/elsewhere".to_string();
        selector.toggle_scope();
        super::tests::drain_all_scan(&mut selector);
        let ids: Vec<String> = selector
            .visible_indices()
            .iter()
            .map(|index| selector.sessions[*index].id.clone())
            .collect();
        assert!(ids.contains(&"x1".to_string()), "All 应看到 x1：{ids:?}");
    }
}

#[cfg(test)]
mod f191_tests {
    use super::{scan_all_sessions, scan_sessions};

    fn seed(dir: &std::path::Path, id: &str) {
        let line = format!(
            "{{\"type\":\"session\",\"version\":3,\"id\":\"{id}\",\"timestamp\":\"2026-01-01T00:00:00.000Z\",\"cwd\":\"/w\"}}\n"
        );
        std::fs::write(dir.join(format!("{id}.jsonl")), line).expect("写会话");
    }

    /// **mtime 相同的会话必须有确定的先后**。
    ///
    /// 只按 `modified_ms` 排序时，同时间戳的相对顺序由 `read_dir` 的返回顺序决定，
    /// 而那个顺序在 POSIX 上**没有保证**（不同文件系统、不同批次都可能变）。
    /// `/resume` 的选中项与回归对拍都依赖顺序稳定，所以次级判据取路径。
    #[test]
    fn equal_mtime_sessions_have_a_stable_order() {
        let dir = tempfile::tempdir().expect("dir");
        for id in ["zz", "aa", "mm"] {
            seed(dir.path(), id);
        }
        let first: Vec<String> = scan_sessions(dir.path())
            .iter()
            .map(|row| row.id.clone())
            .collect();
        // 连续多次扫描必须完全一致（且按 id 升序，因为 mtime 相同）。
        for _ in 0..5 {
            let again: Vec<String> = scan_sessions(dir.path())
                .iter()
                .map(|row| row.id.clone())
                .collect();
            assert_eq!(again, first, "同 mtime 的顺序必须稳定");
        }
        assert_eq!(first, vec!["aa", "mm", "zz"], "次级按路径/ID 升序");
    }

    /// 跨分区的 `All` 列表同样要有确定的次级顺序。
    #[test]
    fn equal_mtime_across_partitions_is_stable() {
        let root = tempfile::tempdir().expect("root");
        for (partition, id) in [("--p1--", "zz"), ("--p2--", "aa")] {
            let dir = root.path().join(partition);
            std::fs::create_dir_all(&dir).expect("建分区");
            seed(&dir, id);
        }
        let first: Vec<String> = scan_all_sessions(root.path())
            .iter()
            .map(|row| row.id.clone())
            .collect();
        for _ in 0..5 {
            let again: Vec<String> = scan_all_sessions(root.path())
                .iter()
                .map(|row| row.id.clone())
                .collect();
            assert_eq!(again, first, "聚合列表的顺序必须稳定");
        }
        // 按完整路径排序：`--p1--/zz` 在 `--p2--/aa` 之前。
        assert_eq!(first, vec!["zz", "aa"]);
    }

    #[test]
    fn scan_session_file_skips_bad_json_lines() {
        let dir = tempfile::tempdir().expect("tmp");
        let path = dir.path().join("mixed.jsonl");
        std::fs::write(
            &path,
            concat!(
                "{\"type\":\"session\",\"version\":3,\"id\":\"s1\",\"timestamp\":\"2026-01-01T00:00:00.000Z\",\"cwd\":\"/work\"}\n",
                "{\"type\":\"message\",\"id\":\"m1\",\"timestamp\":\"2026-01-01T00:00:01.000Z\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"hello\"}]}}\n",
                "this is not json\n",
                "{\"type\":\"message\",\"id\":\"m2\",\"timestamp\":\"2026-01-01T00:00:02.000Z\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"world\"}]}}\n"
            ),
        )
        .expect("write");
        let row = super::scan_session_file(&path).expect("坏行不应让整份会话被跳过");
        assert_eq!(row.id, "s1");
        assert_eq!(row.message_count, 2);
        assert_eq!(row.summary.as_deref(), Some("hello"));
        // 第一行就不是 header 的文件仍然无效。
        let bad = dir.path().join("no-header.jsonl");
        std::fs::write(&bad, "not json\n{\"type\":\"message\"}\n").expect("write");
        assert!(super::scan_session_file(&bad).is_none());
    }
}

#[cfg(test)]
mod resume_tree_fast_path_tests {
    use super::*;

    fn write_file(dir: &tempfile::TempDir, name: &str, body: &str) -> std::path::PathBuf {
        let path = dir.path().join(name);
        std::fs::write(&path, body).expect("写会话");
        path
    }

    #[test]
    fn fast_scan_handles_reordered_fields_huge_tool_result_and_bom_crlf() {
        let dir = tempfile::tempdir().expect("tmp");
        let huge = "X".repeat(200_000);
        let system_line = format!(
            r#"{{"type":"message","timestamp":"2026-01-01T00:00:03.000Z","message":{{"role":"system","content":"{}"}}}}"#,
            huge
        );
        let tool_line = format!(
            r#"{{"type":"message","timestamp":"2026-01-01T00:00:05.000Z","message":{{"role":"toolResult","content":[{{"type":"text","text":"{}"}}]}}}}"#,
            huge
        );
        let body = format!(
            "\u{feff}{}\r\n{}\r\n{}\r\n{}\r\n{}\r\nnot-json\r\n{}\r\n{}\r\n",
            r#"{"type":"session","version":3,"id":"s1","timestamp":"2026-01-01T00:00:01.000Z","cwd":"/w"}"#,
            r#"{"message":{"content":[{"text":"第一块","type":"text"},{"type":"image"},{"text":" 第二块 ","type":"text"}],"role":"user"},"type":"message","timestamp":"2026-01-01T00:00:02.000Z"}"#,
            system_line,
            tool_line,
            r#"{"type":"message","timestamp":"2026-01-01T00:00:04.000Z","message":{"role":"assistant","content":"回答"}}"#,
            r#"{"type":"session_info","name":"  我的会话  "}"#,
            r#"{"type":"message","timestamp":"2026-01-01T00:00:06.000Z","message":{"role":"user","content":{"bad":1}}}"#,
        );
        let path = write_file(&dir, "a.jsonl", &body);
        let row = scan_session_file(&path).expect("应识别为会话");
        assert_eq!(row.cwd, "/w");
        assert_eq!(row.id, "s1");
        assert_eq!(row.name.as_deref(), Some("我的会话"));
        assert_eq!(
            row.message_count, 4,
            "坏 content 行被跳过；4 条有效 message"
        );
        assert_eq!(row.summary.as_deref(), Some("第一块  第二块"));
        assert_eq!(row.all_messages_text, "第一块  第二块 回答");
        assert_eq!(
            row.modified_ms,
            parse_rfc3339_ms("2026-01-01T00:00:05.000Z").expect("时间")
        );
    }

    #[test]
    fn tree_rows_fast_path_skips_huge_tool_result_and_applies_later_labels() {
        let dir = tempfile::tempdir().expect("tmp");
        let huge = "Y".repeat(200_000);
        let tool_line = format!(
            r#"{{"type":"message","id":"t1","parentId":"u1","message":{{"role":"toolResult","content":[{{"type":"text","text":"首行\n{}"}}]}}}}"#,
            huge
        );
        let body = format!(
            "\u{feff}{}\r\n{}\r\n{}\r\n{}\r\n{}\r\n{}\r\n{}\r\n{}\r\n",
            r#"{"type":"session","version":3,"id":"s1","timestamp":"2026-01-01T00:00:01.000Z","cwd":"/w"}"#,
            r#"{"message":{"role":"user","content":[{"type":"text","text":"第一行\n第二行"}]},"type":"message","id":"u1","parentId":null}"#,
            tool_line,
            r#"{"type":"label","id":"l1","targetId":"u1","label":"标记","timestamp":"2026-01-01T00:00:02.000Z"}"#,
            r#"{"type":"message","id":"a1","parentId":"u1","message":{"role":"assistant","content":"回答\n更多"}}"#,
            r#"not-json"#,
            r#"{"type":"message","id":"missing-message"}"#,
            r#"{"type":"message","id":"null-message","message":null}"#,
        );
        let path = write_file(&dir, "t.jsonl", &body);
        let rows = tree_rows_from_session(&path).expect("tree rows");
        let kinds: Vec<TreeRowKind> = rows.iter().map(|row| row.kind).collect();
        assert_eq!(
            kinds,
            vec![
                TreeRowKind::User,
                TreeRowKind::Other,
                TreeRowKind::Assistant,
                TreeRowKind::Other
            ],
            "missing message 被跳过；null message 归 Other"
        );
        assert_eq!(rows[0].text, "第一行");
        assert_eq!(rows[0].label.as_deref(), Some("标记"));
        assert!(rows[0].label_time.is_some(), "后面的 label 应回填");
        assert_eq!(rows[1].text, "首行", "超大 toolResult 只取首行摘要");
        assert_eq!(rows[2].text, "回答");
        assert!(rows[3].text.is_empty());
    }

    #[test]
    fn tree_selector_cache_invalidates_when_rows_are_replaced() {
        let old = TreeSelector::new(vec![TreeRow {
            kind: TreeRowKind::User,
            label: None,
            label_time: None,
            parent_id: None,
            id: "old".to_string(),
            text: "旧行".to_string(),
        }]);
        let mut selector = old.clone();
        assert!(selector.lines(100).iter().any(|line| line.contains("旧行")));
        let _ = selector.visible_indices();
        selector.rows = vec![TreeRow {
            kind: TreeRowKind::User,
            label: None,
            label_time: None,
            parent_id: None,
            id: "new".to_string(),
            text: "新行".to_string(),
        }];
        let lines = selector.lines(100);
        assert!(lines.iter().any(|line| line.contains("新行")));
        assert!(!lines.iter().any(|line| line.contains("旧行")));
    }
}
