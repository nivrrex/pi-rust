//! Fullscreen（alt-screen）视口：滚动、滚动条、增量搜索、提示跳转。
//!
//! 对应 ref `packages/tui/src/tui-alt-screen.ts`（视口/滚动/搜索接线）、
//! `packages/tui/src/components/scroll-view.ts`（滚动模型）、
//! `packages/tui/src/alt-screen-search.ts`（搜索匹配）。
//!
//! **设计取舍**：pi-rs 的渲染是"整帧生成 + 行切片"，不重建 ref 的组件树。
//! 因此这里不复刻 `ScrollView`/`VStack` 组件，而是把已渲染好的**整帧**按
//! "正文 / 停靠区"切开，再按 `scroll_top` 切片——可观察行为（能滚到哪、
//! 首尾在哪、提示跳转落在哪、搜索命中怎么高亮）与 ref 一致。
//!
//! 停靠区 = 编辑器 + 页脚（以及打开中的面板）：ref 的 dock 同样固定在底部
//! （`chat-viewport.ts:createChatViewport` 的 `VStack([transcript, dock])`）。

use crate::style::{LineStyle, Span};
use crate::{StyledFrame, TranscriptItem};

/// 滚动条字符（ref `scroll-view.ts` 的默认字形：`│` 轨道、`█` 滑块）。
const SCROLLBAR_TRACK: char = '│';
const SCROLLBAR_THUMB: char = '█';

/// 搜索的一次命中：全局行号 + 该行内的**可见列**区间（左闭右开）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SearchMatch {
    /// 在**整篇正文**（未裁剪）里的行号。
    pub line: usize,
    /// 起始可见列。
    pub start: usize,
    /// 结束可见列（不含）。
    pub end: usize,
}

/// 全屏滚动条模式（ref `ScrollViewScrollbar`：`auto` / `always` / `hidden`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ScrollbarMode {
    /// 内容超出视口时显示（默认）。
    #[default]
    Auto,
    /// 只要视口高度大于 0 就显示。
    Always,
    /// 始终隐藏。
    Hidden,
}

/// 增量搜索状态（ref `alt-screen-search.ts`）。
#[derive(Debug, Clone, Default)]
pub struct SearchState {
    /// 查询串。
    pub query: String,
    /// 全部命中（按行号升序）。
    pub matches: Vec<SearchMatch>,
    /// 当前命中下标（`matches` 内）。
    pub current: usize,
}

impl SearchState {
    /// 按正文重新计算命中（ref `findMatches`：**大小写不敏感**的逐行子串匹配）。
    fn recompute(&mut self, document: &[String]) {
        self.matches.clear();
        if self.query.is_empty() {
            self.current = 0;
            return;
        }
        let needle = self.query.to_lowercase();
        if needle.is_empty() {
            self.current = 0;
            return;
        }
        for (line_index, raw) in document.iter().enumerate() {
            // 搜索语料是去掉转义序列后的可见文本；列号按显示宽度累计，
            // **禁止**用 `to_lowercase()` 后的字节偏移去切原串（`İ`/`ẞ` 等
            // 折叠会改变字节长度，切到非字符边界会直接 panic）。
            let plain = crate::strip_ansi(raw);
            let chars: Vec<(usize, char, usize)> = plain
                .char_indices()
                .scan(0usize, |col, (idx, ch)| {
                    let start_col = *col;
                    *col += unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
                    Some((idx, ch, start_col))
                })
                .collect();
            let mut start_index = 0usize;
            while start_index < chars.len() {
                let mut folded = String::new();
                let mut end_index = start_index;
                let mut matched_end = None;
                while end_index < chars.len() {
                    folded.extend(chars[end_index].1.to_lowercase());
                    let ch = chars[end_index].1;
                    let next_col = chars[end_index].2
                        + unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
                    end_index += 1;
                    if folded.len() >= needle.len() {
                        if folded == needle || folded.starts_with(&needle) {
                            matched_end = Some((end_index, next_col));
                        }
                        break;
                    }
                }
                if let Some((next_start, end_col)) = matched_end {
                    let start_col = chars[start_index].2;
                    if end_col > start_col {
                        self.matches.push(SearchMatch {
                            line: line_index,
                            start: start_col,
                            end: end_col,
                        });
                    }
                    start_index = next_start;
                } else {
                    start_index += 1;
                }
            }
        }
        if self.current >= self.matches.len() {
            self.current = 0;
        }
    }

    /// 当前命中（`None` = 无查询或无命中）。
    #[must_use]
    pub fn current_match(&self) -> Option<SearchMatch> {
        self.matches.get(self.current).copied()
    }
}

/// 一个文本选择（文档坐标：行号 + 该行内的可见列，右端不含）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Selection {
    /// 锚点（按下时所在格）。
    pub anchor: (usize, usize),
    /// 当前焦点（拖动时更新）。
    pub focus: (usize, usize),
}

impl Selection {
    /// 规范化的起止（按 `(行, 列)` 升序）。
    #[must_use]
    fn bounds(&self) -> ((usize, usize), (usize, usize)) {
        if self.anchor <= self.focus {
            (self.anchor, self.focus)
        } else {
            (self.focus, self.anchor)
        }
    }
}

/// 选择粒度（ref `SelectionGranularity`）：单击按字符、双击按词、三击按行。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SelectionGranularity {
    /// 字符级。
    #[default]
    Character,
    /// 词级（双击；`/`、`-` 视为连接符，path/kebab 整体选中）。
    Word,
    /// 行级（三击）。
    Line,
}

/// Alt-screen 会话状态（滚动位置 + 搜索 + 复制提示）。
#[derive(Debug, Clone)]
pub struct AltScreen {
    /// 正文顶部相对整篇正文的行偏移。
    pub scroll_top: usize,
    /// 是否跟随输出末尾（ref `ScrollView.follow: "end"` 的 `followingEnd`）。
    pub following: bool,
    /// 兼容旧字段：`Auto` 模式下是否允许显示滚动条（内容超出视口才显示）。
    pub scrollbar: bool,
    /// 滚动条策略（ref `ScrollViewScrollbar`）。
    pub scrollbar_mode: ScrollbarMode,
    /// 增量搜索（`None` = 未打开）。
    pub search: Option<SearchState>,
    /// 复制成功提示的剩余帧数（ref `AltScreenFlashContainer` 的 5s 闪烁，这里按帧计）。
    pub flash_frames: u16,
    /// 复制失败提示文本（`None` = 无）。ref 把错误信息闪 5s。
    pub flash_message: Option<String>,
    /// **最近一次渲染**得到的正文总行数（滚动范围的上界来源）。
    pub document_len: usize,
    /// **最近一次渲染**得到的提示（user 消息）行号，升序。
    pub prompt_lines: Vec<usize>,
    /// **最近一次渲染**得到的视口高度（正文可见行数）。
    pub viewport_height: usize,
    /// 搜索打开时缓存的**正文行**（只在搜索期间填充：每帧克隆一次，
    /// 让搜索输入不必重渲染就能重算命中）。
    pub search_document: Vec<String>,
    /// 正文行缓存（**总是**填充：选择要按文档坐标取文本）。
    pub document: Vec<String>,
    /// 当前文本选择（`None` = 无）。
    pub selection: Option<Selection>,
    /// 是否"按下并拖动"中（决定抬起时是否复制）。
    pub selection_active: bool,
    /// 抬起时自动复制（ref `copyOnSelect`，fullscreen 默认 true）。
    pub copy_on_select: bool,
    /// 当前选择的粒度（ref `selectionGranularity`）。
    pub granularity: SelectionGranularity,
    /// 按下时的**初始选择范围**（双击/三击后拖动时以它为基准，ref `selectionInitialRange`）。
    pub selection_initial: Option<Selection>,
    /// 上一次点击（用于 500ms 内的双击/三击判定）：
    /// `(时间, 计数, 行号, 选中起点列, 终点列)`。
    pub last_click: Option<(std::time::Instant, u32, usize, usize, usize)>,
    /// 拖动指针（屏幕坐标，自动滚动时用它重算焦点）。
    pub drag_pointer: Option<(usize, usize)>,
    /// 上一帧可见的 Kitty 图片 id（离屏后要发删除序列，ref `prepareKittyScreen`）。
    pub visible_image_ids: Vec<u32>,
    /// 回到底部指示器文本（ref `scrollToEndIndicator` 回调的返回值；`None` = 不绘制）。
    pub scroll_to_end_indicator: Option<String>,
    /// 回到底部指示器样式（ref `theme.bg("selectedBg", theme.fg("text", label))`）。
    pub scroll_to_end_style: LineStyle,
    /// 最近一次 `compose` 画出的回到底部指示器命中区域 `(row, column, width)`。
    pub scroll_to_end_rect: Option<(usize, usize, usize)>,
}

impl Default for AltScreen {
    fn default() -> Self {
        Self {
            scroll_top: 0,
            following: true,
            scrollbar: true,
            scrollbar_mode: ScrollbarMode::Auto,
            search: None,
            flash_frames: 0,
            flash_message: None,
            document_len: 0,
            prompt_lines: Vec::new(),
            viewport_height: 0,
            search_document: Vec::new(),
            document: Vec::new(),
            selection: None,
            selection_active: false,
            copy_on_select: true,
            granularity: SelectionGranularity::Character,
            selection_initial: None,
            last_click: None,
            drag_pointer: None,
            visible_image_ids: Vec::new(),
            scroll_to_end_indicator: None,
            scroll_to_end_style: LineStyle::default(),
            scroll_to_end_rect: None,
        }
    }
}

impl AltScreen {
    /// 正文最大滚动偏移（`document_len - viewport_height`，不小于 0）。
    #[must_use]
    pub fn max_scroll_top(&self) -> usize {
        self.document_len.saturating_sub(self.viewport_height)
    }

    /// 当前实际滚动位置（跟随末尾时取最大值）。
    #[must_use]
    pub fn effective_top(&self) -> usize {
        if self.following {
            self.max_scroll_top()
        } else {
            self.scroll_top.min(self.max_scroll_top())
        }
    }

    /// 按行滚动（负数向上）。`follow` 在滚到末尾时重新开启。
    pub fn scroll_by(&mut self, lines: isize) {
        let max = self.max_scroll_top();
        let current = self.effective_top() as isize;
        let next = (current + lines).clamp(0, max as isize) as usize;
        self.scroll_top = next;
        self.following = next == max;
    }

    /// 滚到顶（ref `scrollToStart`）。
    pub fn scroll_to_top(&mut self) {
        self.scroll_top = 0;
        self.following = self.max_scroll_top() == 0;
    }

    /// 滚到底（ref `scrollToEnd`）。
    /// 当前配置下是否应显示滚动条（ref `ScrollView.isScrollbarVisible`）。
    #[must_use]
    pub fn scrollbar_visible(&self, document_len: usize, viewport_height: usize) -> bool {
        match self.scrollbar_mode {
            ScrollbarMode::Hidden => false,
            ScrollbarMode::Always => viewport_height > 0,
            ScrollbarMode::Auto => self.scrollbar && document_len > viewport_height,
        }
    }

    pub fn scroll_to_bottom(&mut self) {
        self.scroll_top = self.max_scroll_top();
        self.following = true;
    }

    /// 半页（ref `halfPageUp/Down`：`viewport / 2`）。
    pub fn half_page(&mut self, down: bool) {
        let step = (self.viewport_height / 2).max(1) as isize;
        self.scroll_by(if down { step } else { -step });
    }

    /// 整页（ref `pageUp/Down`：`viewport - 4` 的重叠，`PAGE_SCROLL_OVERLAP`）。
    pub fn page(&mut self, down: bool) {
        let step = self.viewport_height.saturating_sub(4).max(1) as isize;
        self.scroll_by(if down { step } else { -step });
    }

    /// 跳到上/下一条**提示**（user 消息）的行（ref `scrollToPrompt`）。
    ///
    /// 判定用"提示行号相对当前视口顶"：向下取第一行 `> top`，向上取最后一行 `< top`。
    pub fn scroll_to_prompt(&mut self, forward: bool) {
        let top = self.effective_top();
        let target = if forward {
            self.prompt_lines.iter().copied().find(|line| *line > top)
        } else {
            self.prompt_lines
                .iter()
                .copied()
                .rev()
                .find(|line| *line < top)
        };
        if let Some(line) = target {
            let max = self.max_scroll_top();
            self.scroll_top = line.min(max);
            self.following = self.scroll_top == max;
        }
    }

    /// 打开搜索（ref `toggleSearch`：已打开则关闭）。
    pub fn toggle_search(&mut self) {
        if self.search.is_some() {
            self.search = None;
        } else {
            self.search = Some(SearchState::default());
        }
    }

    /// 关闭搜索（Esc）。
    pub fn close_search(&mut self) {
        self.search = None;
    }

    /// 搜索输入一个字符。
    pub fn search_push(&mut self, ch: char, document: &[String]) {
        if let Some(search) = self.search.as_mut() {
            search.query.push(ch);
            search.recompute(document);
            self.focus_match();
        }
    }

    /// 搜索删除一个字符。
    pub fn search_pop(&mut self, document: &[String]) {
        if let Some(search) = self.search.as_mut() {
            search.query.pop();
            search.recompute(document);
            self.focus_match();
        }
    }

    /// 下一个/上一个命中（ref `searchNext` / `searchPrevious`，循环回绕）。
    pub fn search_step(&mut self, forward: bool) {
        let Some(search) = self.search.as_mut() else {
            return;
        };
        if search.matches.is_empty() {
            return;
        }
        let len = search.matches.len();
        search.current = if forward {
            (search.current + 1) % len
        } else {
            (search.current + len - 1) % len
        };
        self.focus_match();
    }

    /// 把视口滚到当前命中所在行（命中行居中偏上）。
    fn focus_match(&mut self) {
        let Some(line) = self.search.as_ref().and_then(SearchState::current_match) else {
            return;
        };
        let max = self.max_scroll_top();
        // ref 的 `scrollIntoView`：命中行进入视口即可，这里让它在视口上部 1/3 处。
        let margin = self.viewport_height / 3;
        self.scroll_top = line.line.saturating_sub(margin).min(max);
        self.following = self.scroll_top == max;
    }

    /// 词级选择范围（ref `getWordSelection`）：`/` 与 `-` 是**连接符**，
    /// 因此 `src/main.rs`、`kebab-case` 会被整体选中；标点与空白不可选。
    #[must_use]
    pub fn word_range(&self, line: usize, column: usize) -> Option<(usize, usize)> {
        let text = crate::strip_ansi(self.document.get(line)?);
        // 切成"段"：每段是 `(起点列, 终点列, 可选, 连接符)`。
        //
        // 连续**词字符**合成一段（对应 `Intl.Segmenter` 的 word 段）；`/`、`-` 各自
        // 单列一段并标为连接符——这样 `src/main`、`kebab-case` 能跨连接符合并，
        // 而 `.` 之类的标点不可选、会截断（ref 的 `canJoin` 也是这样）。
        let mut segments: Vec<(usize, usize, bool, bool)> = Vec::new();
        let mut start = 0usize;
        for ch in text.chars() {
            let width = unicode_width::UnicodeWidthChar::width(ch)
                .unwrap_or(0)
                .max(1);
            let joiner = ch == '/' || ch == '-';
            let word = ch.is_alphanumeric() || ch == '_';
            let selectable = word || joiner;
            if word {
                if let Some(last) = segments.last_mut() {
                    // 上一段也是词字符（可选且非连接符）⇒ 合并进来。
                    if last.2 && !last.3 {
                        last.1 = start + width;
                        start += width;
                        continue;
                    }
                }
            }
            segments.push((start, start + width, selectable, joiner));
            start += width;
        }
        let index = segments
            .iter()
            .position(|(from, to, _, _)| column >= *from && column < *to)?;
        if !segments[index].2 {
            return None;
        }
        // 连接规则（ref `canJoin`）：两侧都可选，且至少一侧是连接符。
        let can_join = |left: (usize, usize, bool, bool), right: (usize, usize, bool, bool)| {
            left.2 && right.2 && (left.3 || right.3)
        };
        let mut from = segments[index].0;
        let mut to = segments[index].1;
        let mut cursor = index;
        while cursor > 0 && can_join(segments[cursor - 1], segments[cursor]) {
            cursor -= 1;
            from = segments[cursor].0;
        }
        let mut cursor = index;
        while cursor + 1 < segments.len() && can_join(segments[cursor], segments[cursor + 1]) {
            cursor += 1;
            to = segments[cursor].1;
        }
        Some((from, to))
    }

    /// 行级选择范围（ref `getLineSelection`）：整行（到该行可见宽度）。
    #[must_use]
    pub fn line_range(&self, line: usize) -> (usize, usize) {
        let width = self
            .document
            .get(line)
            .map_or(0, |text| crate::display_width(&crate::strip_ansi(text)));
        (0, width)
    }

    /// 按下（屏幕坐标 → 文档坐标由调用方换算好传入）：按 500ms 内的连续点击
    /// 决定本次粒度（1=字符 / 2=词 / 3=行，ref `getClickCount`）。
    pub fn press_selection(&mut self, line: usize, column: usize) {
        let word = self.word_range(line, column);
        let now = std::time::Instant::now();
        let count = match (word, self.last_click) {
            (Some((from, to)), Some((then, previous, row, last_from, last_to)))
                if now.duration_since(then) <= std::time::Duration::from_millis(500)
                    && row == line
                    && last_from == from
                    && last_to == to =>
            {
                (previous % 3) + 1
            }
            _other => 1,
        };
        self.last_click = word.map(|(from, to)| (now, count, line, from, to));
        let range = match (count, word) {
            (2, Some((from, to))) => Some((line, from, line, to)),
            (3, _other) => {
                let (from, to) = self.line_range(line);
                Some((line, from, line, to))
            }
            _other => None,
        };
        self.granularity = match count {
            2 if range.is_some() => SelectionGranularity::Word,
            3 => SelectionGranularity::Line,
            _other => SelectionGranularity::Character,
        };
        match range {
            Some((start_line, start_col, end_line, end_col)) => {
                self.selection_initial = Some(Selection {
                    anchor: (start_line, start_col),
                    focus: (end_line, end_col),
                });
                self.selection = self.selection_initial;
            }
            None => {
                self.selection_initial = None;
                self.selection = Some(Selection {
                    anchor: (line, column),
                    focus: (line, column),
                });
            }
        }
        self.selection_active = true;
        self.drag_pointer = Some((column, line));
    }

    /// 拖动：字符级直接移动焦点；词/行级按**按下时的范围**重算（ref `updateSelectionFocus`）。
    /// 返回是否发生了滚动（自动滚动时调用方需要重绘）。
    pub fn drag_selection_at(&mut self, line: usize, column: usize) -> bool {
        self.drag_pointer = Some((column, line));
        match (self.granularity, self.selection_initial) {
            (SelectionGranularity::Character, _) | (_, None) => {
                if let Some(selection) = self.selection.as_mut() {
                    selection.focus = (line, column);
                }
            }
            (granularity, Some(initial)) => {
                let range = match granularity {
                    SelectionGranularity::Word => self
                        .word_range(line, column)
                        .map(|(from, to)| (line, from, line, to)),
                    SelectionGranularity::Line => {
                        let (from, to) = self.line_range(line);
                        Some((line, from, line, to))
                    }
                    SelectionGranularity::Character => None,
                };
                let Some((start_line, start_col, end_line, end_col)) = range else {
                    return false;
                };
                // 目标在初始范围之前 ⇒ 锚点取初始终点；否则锚点取初始起点。
                let before = (start_line, start_col) < initial.anchor;
                self.selection = Some(if before {
                    Selection {
                        anchor: initial.focus,
                        focus: (start_line, start_col),
                    }
                } else {
                    Selection {
                        anchor: initial.anchor,
                        focus: (end_line, end_col),
                    }
                });
            }
        }
        false
    }

    /// 自动滚动方向：指针在视口上方 ⇒ -1，下方 ⇒ +1（ref `updateSelectionAutoScroll`）。
    #[must_use]
    pub fn autoscroll_direction(
        &self,
        pointer_y: usize,
        viewport_top: usize,
        viewport_height: usize,
    ) -> i32 {
        if viewport_height == 0 {
            return 0;
        }
        let bottom = viewport_top + viewport_height - 1;
        if pointer_y <= viewport_top {
            -1
        } else if pointer_y >= bottom {
            1
        } else {
            0
        }
    }

    /// 按下：开始一个新的选择（文档坐标）。
    pub fn begin_selection(&mut self, line: usize, column: usize) {
        self.selection = Some(Selection {
            anchor: (line, column),
            focus: (line, column),
        });
        self.selection_active = true;
    }

    /// 拖动：更新选择焦点。
    pub fn drag_selection(&mut self, line: usize, column: usize) {
        if !self.selection_active {
            return;
        }
        if let Some(selection) = self.selection.as_mut() {
            selection.focus = (line, column);
        }
    }

    /// 抬起：结束拖动。返回是否应复制（`copy_on_select` 且选择非空）。
    pub fn finish_selection(&mut self) -> bool {
        let was_active = self.selection_active;
        self.selection_active = false;
        if !was_active {
            return false;
        }
        self.copy_on_select && self.selection_text().is_some_and(|text| !text.is_empty())
    }

    /// 当前选择的纯文本（ref `getActiveSelectionText`）。
    ///
    /// 逐行取 `[start_col, end_col)`；单行时只取一段。列按**字符**计。
    #[must_use]
    pub fn selection_text(&self) -> Option<String> {
        let selection = self.selection?;
        let ((start_line, start_col), (end_line, end_col)) = selection.bounds();
        if start_line == end_line && start_col == end_col {
            return None;
        }
        let mut out = String::new();
        for line_index in start_line..=end_line {
            let Some(line) = self.document.get(line_index) else {
                break;
            };
            let plain = crate::strip_ansi(line);
            let line_width = crate::display_width(&plain);
            let from = if line_index == start_line {
                start_col
            } else {
                0
            };
            let to = if line_index == end_line {
                end_col
            } else {
                line_width
            };
            let text = plain_slice_columns(&plain, from, to.min(line_width));
            if line_index > start_line {
                out.push('\n');
            }
            out.push_str(text.trim_end_matches(' '));
        }
        Some(out)
    }

    /// 搜索框里显示的查询串（诊断/测试用）。
    #[must_use]
    pub fn search_query(&self) -> Option<&str> {
        self.search.as_ref().map(|search| search.query.as_str())
    }

    /// 搜索匹配总数与当前位置（`None` = 未打开）。
    #[must_use]
    pub fn search_status(&self) -> Option<(usize, usize)> {
        self.search.as_ref().map(|search| {
            let total = search.matches.len();
            let current = if total == 0 { 0 } else { search.current + 1 };
            (current, total)
        })
    }
}

/// 一次 fullscreen 渲染的产物。
pub struct AltFrame {
    /// 视口 + 停靠区的整帧（长度 = `rows`）。
    pub frame: StyledFrame,
    /// 正文总行数（滚动范围）。
    pub document_len: usize,
    /// 视口高度（正文可见行数）。
    pub viewport_height: usize,
    /// 提示（user 消息）在正文里的行号。
    pub prompt_lines: Vec<usize>,
    /// 正文行（选择取文本用；与 `document_len` 等长）。
    pub document: Vec<String>,
    /// 回到底部指示器的命中区域 `(row, column, width)`；未绘制时为 `None`。
    pub scroll_to_end_rect: Option<(usize, usize, usize)>,
}

/// 把整帧切成"正文 + 停靠区"，按 `alt` 的滚动位置做视口裁剪。
///
/// `base` 来自 [`crate::render_all_marker_cached_styled`]；`item_starts` 是每条
/// transcript 条目的起始行；`panel_start` 是 `state.panel` 的起始行（`None` = 无面板）。
#[must_use]
#[expect(
    clippy::too_many_arguments,
    reason = "组合视图需要同时传状态/尺寸/焦点信息，拆结构体会在 5 个调用点重复装配"
)]
pub fn compose(
    base: StyledFrame,
    item_starts: &[usize],
    image_ranges: &[(usize, u32)],
    panel_start: Option<usize>,
    items: &[TranscriptItem],
    rows: usize,
    cols: usize,
    chrome_lines: usize,
    alt: &AltScreen,
) -> AltFrame {
    // **停靠区起点**：有面板时从面板第一行开始（面板必须始终可见，ref 把它放在 dock），
    // 否则取编辑器上方那一段固定 chrome（编辑器框 + 页脚 = 5 行，扩展状态行存在时 6 行）。
    // 停靠区起点：有面板时从面板第一行开始（面板必须始终可见，ref 把它放在 dock），
    // 否则从**编辑器框上边框**开始（调用方按主屏口径给出 `chrome_lines`：
    // 编辑器 3 行 + 页脚 2 行，扩展状态行存在时再多 1 行）。
    let split = panel_start.unwrap_or_else(|| base.lines.len().saturating_sub(chrome_lines));
    let split = split.min(base.lines.len());
    let document_len = split;
    // 面板存在时，编辑器 chrome 仍在 split 之后（面板插在正文与编辑器之间）。
    let dock_len = base.lines.len().saturating_sub(split);
    let viewport_height = rows.saturating_sub(dock_len).max(1);

    let max_top = document_len.saturating_sub(viewport_height);
    let top = if alt.following {
        max_top
    } else {
        alt.scroll_top.min(max_top)
    };

    let mut lines: Vec<String> = Vec::with_capacity(rows);
    let mut styles: Vec<Option<LineStyle>> = Vec::with_capacity(rows);
    let mut spans: Vec<Vec<Span>> = Vec::with_capacity(rows);

    let end = (top + viewport_height).min(document_len);
    // **图片纵向裁剪**（ref `tui-alt-screen.ts` 的 `cropKittyImageLine` 用法）：
    // 图片顶部被滚出视口时，序列行本身已被裁掉；把**裁剪后的序列**放到它第一个
    // 可见行上（`y=`/`h=`/`r=` 按隐藏行换算），否则终端会从图片顶部重画、内容错位。
    let mut image_overrides: std::collections::HashMap<usize, String> =
        std::collections::HashMap::new();
    if super::image::images_protocol() == Some(super::image::ImageProtocol::Kitty) {
        for (start, rows) in image_ranges {
            let image_end = (*start + *rows as usize).min(document_len);
            if *start >= top || image_end <= top {
                continue;
            }
            let hidden = top - *start;
            let visible = image_end.saturating_sub(top);
            if let Some(sequence) = base.lines.get(*start) {
                image_overrides.insert(
                    top,
                    super::image::crop_kitty_image_line(
                        sequence,
                        u32::try_from(hidden).unwrap_or(u32::MAX),
                        u32::try_from(visible).unwrap_or(u32::MAX),
                    ),
                );
            }
        }
    }
    for index in top..end {
        lines.push(
            image_overrides
                .get(&index)
                .cloned()
                .unwrap_or_else(|| base.lines[index].clone()),
        );
        styles.push(base.styles.get(index).copied().flatten());
        spans.push(base.spans.get(index).cloned().unwrap_or_default());
    }
    // 正文不足一屏：补空行（ref 里正文在上、dock 贴底）。
    while lines.len() < viewport_height {
        lines.push(String::new());
        styles.push(None);
        spans.push(Vec::new());
    }
    // 停靠区原样接在后面。
    for index in split..base.lines.len() {
        lines.push(base.lines[index].clone());
        styles.push(base.styles.get(index).copied().flatten());
        spans.push(base.spans.get(index).cloned().unwrap_or_default());
    }
    lines.truncate(rows);
    styles.truncate(rows);
    spans.truncate(rows);
    while lines.len() < rows {
        lines.push(String::new());
        styles.push(None);
        spans.push(Vec::new());
    }

    // 搜索高亮（只影响**可见**行）：普通命中下划线，当前命中反显。
    if let Some(search) = alt.search.as_ref() {
        let current = search.current_match();
        for matched in &search.matches {
            if matched.line < top || matched.line >= end {
                continue;
            }
            let row = matched.line - top;
            if let Some(line_spans) = spans.get_mut(row) {
                if let Some((start, end)) = lines
                    .get(row)
                    .and_then(|line| plain_byte_range_for_columns(line, matched.start, matched.end))
                {
                    line_spans.push(Span::new(start, end, LineStyle::default().underline()));
                }
            }
        }
        if let Some(matched) = current {
            if matched.line >= top && matched.line < end {
                let row = matched.line - top;
                if let Some(line_spans) = spans.get_mut(row) {
                    if let Some((start, end)) = lines.get(row).and_then(|line| {
                        plain_byte_range_for_columns(line, matched.start, matched.end)
                    }) {
                        line_spans.push(Span::new(start, end, LineStyle::default().inverse()));
                    }
                }
            }
        }
    }

    // 文本选择：选中格加反显（ref 用 `selectedBg`；这里用反显，保证任何主题下可辨）。
    if let Some(selection) = alt.selection {
        let ((start_line, start_col), (end_line, end_col)) = selection.bounds();
        for row in 0..viewport_height {
            let line_index = top + row;
            if line_index < start_line || line_index > end_line {
                continue;
            }
            let Some(raw_line) = lines.get(row) else {
                continue;
            };
            let line_width = crate::display_width(&crate::strip_ansi(raw_line));
            let from = if line_index == start_line {
                start_col
            } else {
                0
            };
            let to = if line_index == end_line {
                end_col
            } else {
                line_width
            };
            let to = to.min(line_width);
            if to <= from {
                continue;
            }
            if let Some(line_spans) = spans.get_mut(row) {
                if let Some((start, end)) = plain_byte_range_for_columns(raw_line, from, to) {
                    line_spans.push(Span::new(start, end, LineStyle::default().inverse()));
                }
            }
        }
    }

    // 回到底部指示器（ref `tui-alt-screen.ts:1623-1645` 的 `compositeScrollToEndIndicator`）：
    // 仅在 follow-end 视口被上滚后，居中覆盖在视口最后一行；搜索/复制提示之后会再覆盖它。
    let mut scroll_to_end_rect = None;
    if let Some(label) = alt.scroll_to_end_indicator.as_deref() {
        if !alt.following && document_len > viewport_height && viewport_height > 0 && cols > 0 {
            let row = viewport_height - 1;
            let image_line = lines
                .get(row)
                .is_some_and(|line| super::image::is_image_line(line));
            if !image_line {
                let label = crate::clamp_to_width(label, cols);
                let label_width = crate::display_width(&label);
                let column = cols.saturating_sub(label_width) / 2;
                let right_edge = if alt.scrollbar_visible(document_len, viewport_height) {
                    cols.saturating_sub(1)
                } else {
                    cols
                };
                let available = right_edge.saturating_sub(column);
                let text = crate::clamp_to_width(&label, available);
                let text_width = crate::display_width(&text);
                if text_width > 0 {
                    let original = lines[row].clone();
                    let (new_line, prefix_bytes) = overlay_text_at_column(&original, column, &text);
                    let start = prefix_bytes;
                    let end = start + text.len();
                    if spans.get(row).is_some_and(Vec::is_empty) {
                        if let Some(base) = styles.get(row).copied().flatten() {
                            if let Some(row_spans) = spans.get_mut(row) {
                                row_spans.push(Span::new(0, plain_text_byte_len(&original), base));
                            }
                        }
                    }
                    if let Some(row_spans) = spans.get_mut(row) {
                        row_spans.retain(|span| span.end <= start || span.start >= end);
                        row_spans.push(Span::new(start, end, alt.scroll_to_end_style));
                    }
                    lines[row] = new_line;
                    scroll_to_end_rect = Some((row, column, text_width));
                }
            }
        }
    }

    // 搜索框：盖在视口底部（ref `alt-screen-search.ts:260-325` 的三行边框盒：
    // 上行 `┌─…─┐`、中行 `│<查询><计数>│`、下行 `└─…─ <按钮> ─┘`）。
    if let Some(search) = alt.search.as_ref() {
        draw_search_box(
            &mut lines,
            &mut styles,
            &mut spans,
            search,
            cols,
            viewport_height,
        );
    }

    // 复制结果提示（ref `AltScreenFlashContainer`：底部浮层，5s 后消失）。
    if alt.flash_frames > 0 {
        if let Some(message) = alt.flash_message.as_deref() {
            if let Some(last) = lines.get_mut(viewport_height.saturating_sub(1)) {
                let width = crate::display_width(last);
                let pad = cols.saturating_sub(width + 2 + message.chars().count());
                let line = format!(" {message}{}", " ".repeat(pad));
                *last = line;
            }
            if let Some(style) = styles.get_mut(viewport_height.saturating_sub(1)) {
                *style = Some(LineStyle::default().inverse());
            }
        }
    }

    // 滚动条：按设置（auto 仅在正文超出视口时）画在最右一列。
    if alt.scrollbar_visible(document_len, viewport_height) && cols > 0 {
        draw_scrollbar(
            &mut lines,
            &mut spans,
            top,
            document_len,
            viewport_height,
            cols,
        );
    }

    // 提示行号：user 消息（以及技能调用，它们同样是一条"提示"）。
    let prompt_lines: Vec<usize> = items
        .iter()
        .enumerate()
        .filter(|(_index, item)| {
            matches!(
                item,
                TranscriptItem::User(_) | TranscriptItem::SkillInvocation { .. }
            )
        })
        .filter_map(|(index, _item)| item_starts.get(index).copied())
        .collect();

    let document = base.lines[..split].to_vec();
    AltFrame {
        document,
        frame: StyledFrame {
            lines,
            styles,
            spans,
        },
        document_len,
        viewport_height,
        prompt_lines,
        scroll_to_end_rect,
    }
}

/// 滚动条几何：`(滑块顶部行, 滑块高度)`（与 [`draw_scrollbar`] 同一套比例）。
#[must_use]
pub fn scrollbar_geometry(
    top: usize,
    document_len: usize,
    viewport_height: usize,
) -> Option<(usize, usize)> {
    if document_len <= viewport_height || viewport_height == 0 {
        return None;
    }
    let thumb = ((viewport_height * viewport_height) as f64 / document_len as f64).round() as usize;
    let thumb = thumb.clamp(1, viewport_height);
    let max_top = document_len.saturating_sub(viewport_height);
    let thumb_top = if max_top == 0 {
        0
    } else {
        ((top as f64 / max_top as f64) * (viewport_height - thumb) as f64).round() as usize
    };
    Some((thumb_top, thumb))
}

impl AltScreen {
    /// 鼠标是否命中最近一帧绘制的"回到底部"指示器（ref `:1018-1023`）。
    #[must_use]
    pub fn scroll_to_end_indicator_hit(&self, column: usize, row: usize) -> bool {
        self.scroll_to_end_rect
            .is_some_and(|(rect_row, rect_column, rect_width)| {
                row == rect_row
                    && column >= rect_column
                    && column < rect_column.saturating_add(rect_width)
            })
    }

    /// 滚动条拖动：把指针行映射回滚动位置（ref `scrollScrollbarToPointer`）。
    ///
    /// `grab_offset` 是按下时指针相对滑块顶部的偏移（点滑块中间时取半高），
    /// 这样拖动时滑块不会"跳"到指针正上方。
    pub fn scrollbar_drag_to(
        &mut self,
        pointer_y: usize,
        grab_offset: usize,
        viewport_height: usize,
    ) {
        let max_top = self.max_scroll_top();
        if viewport_height == 0 || max_top == 0 {
            return;
        }
        let thumb = ((viewport_height * viewport_height) as f64 / self.document_len.max(1) as f64)
            .round() as usize;
        let thumb = thumb.clamp(1, viewport_height);
        let track = viewport_height.saturating_sub(thumb);
        if track == 0 {
            return;
        }
        let desired = pointer_y.saturating_sub(grab_offset).min(track);
        self.scroll_top = (desired as f64 / track as f64 * max_top as f64).round() as usize;
        self.scroll_top = self.scroll_top.min(max_top);
        self.following = self.scroll_top == max_top;
    }
}

/// 画搜索框（ref `alt-screen-search.ts:260-325`）：覆盖视口最后三行。
fn draw_search_box(
    lines: &mut [String],
    styles: &mut [Option<LineStyle>],
    spans: &mut [Vec<Span>],
    search: &SearchState,
    cols: usize,
    viewport_height: usize,
) {
    if cols < 4 || viewport_height < 3 {
        return;
    }
    let inner = cols - 2;
    let first = viewport_height - 3;
    let count = if search.query.is_empty() {
        String::new()
    } else if search.matches.is_empty() {
        "No matches".to_string()
    } else {
        format!("{}/{}", search.current + 1, search.matches.len())
    };
    // 中行：左侧查询串，右侧计数（ref 把计数放右端并用 dim）。
    let mut middle = String::new();
    middle.push('│');
    let room = inner.saturating_sub(crate::display_width(&count));
    let query: String = search.query.chars().take(room.saturating_sub(1)).collect();
    middle.push_str(&query);
    let padding = room.saturating_sub(crate::display_width(&query));
    middle.push_str(&" ".repeat(padding));
    middle.push_str(&count);
    middle.push('│');
    // 下行：左侧横线 + 右端 `↑ prev · ↓ next`（窄终端只留箭头）。
    let previous = "↑";
    let next = "↓";
    let controls = format!("{previous} · {next}");
    let rule = inner.saturating_sub(crate::display_width(&controls) + 2);
    let bottom = format!("└{} {controls} ┘", "─".repeat(rule));

    for (offset, text) in [format!("┌{}┐", "─".repeat(inner)), middle, bottom]
        .into_iter()
        .enumerate()
    {
        let row = first + offset;
        if let Some(line) = lines.get_mut(row) {
            *line = text;
        }
        if let Some(style) = styles.get_mut(row) {
            *style = Some(LineStyle::default());
        }
        if let Some(line_spans) = spans.get_mut(row) {
            line_spans.clear();
            // 计数与按钮用 dim（ref 的 `\x1b[2m`）。
            let width = crate::display_width(lines[row].as_str());
            if offset == 1 && !count.is_empty() {
                let column = width.saturating_sub(crate::display_width(&count) + 1);
                let start = plain_byte_for_column(lines[row].as_str(), column);
                line_spans.push(Span::new(
                    start,
                    start + count.len(),
                    LineStyle::default().dim(),
                ));
            }
        }
    }
}

/// ANSI 转义序列在 `line[start..]`（`start` 指向 ESC 字节）的长度。
fn ansi_sequence_len(line: &str, start: usize) -> usize {
    let bytes = line.as_bytes();
    if bytes.get(start) != Some(&0x1b) {
        return 0;
    }
    let mut index = start + 1;
    match bytes.get(index) {
        Some(b'[') => {
            index += 1;
            while index < bytes.len() && !(0x40..=0x7e).contains(&bytes[index]) {
                index += 1;
            }
            if index < bytes.len() {
                index += 1;
            }
        }
        Some(b']') => {
            while index < bytes.len() {
                if bytes[index] == 0x07 {
                    index += 1;
                    break;
                }
                if bytes[index] == 0x1b && bytes.get(index + 1) == Some(&b'\\') {
                    index += 2;
                    break;
                }
                index += 1;
            }
        }
        Some(_) => index += 1,
        None => {}
    }
    index.min(line.len())
}

/// 纯文本部分的字节长度（跳过 ANSI 转义）。
fn plain_text_byte_len(line: &str) -> usize {
    let bytes = line.as_bytes();
    let mut index = 0usize;
    let mut len = 0usize;
    while index < bytes.len() {
        if bytes[index] == 0x1b {
            index += ansi_sequence_len(line, index);
            continue;
        }
        let Some(ch) = line[index..].chars().next() else {
            break;
        };
        len += ch.len_utf8();
        index += ch.len_utf8();
    }
    len
}

fn plain_char_width(ch: char) -> usize {
    unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0)
}

fn plain_byte_for_column(plain: &str, column: usize) -> usize {
    if column == 0 {
        return 0;
    }
    let mut col = 0usize;
    for (index, ch) in plain.char_indices() {
        let width = plain_char_width(ch);
        if col + width > column {
            return index;
        }
        col += width;
        if col == column {
            return index + ch.len_utf8();
        }
    }
    plain.len()
}

fn plain_byte_range_for_columns(
    line: &str,
    start_col: usize,
    end_col: usize,
) -> Option<(usize, usize)> {
    if end_col <= start_col {
        return None;
    }
    let plain = crate::strip_ansi(line);
    let mut first = None;
    let mut last = None;
    let mut col = 0usize;
    for (index, ch) in plain.char_indices() {
        let width = plain_char_width(ch);
        let next = col + width;
        let overlaps = if width == 0 {
            col >= start_col && col < end_col
        } else {
            next > start_col && col < end_col
        };
        if overlaps {
            if first.is_none() {
                first = Some(index);
            }
            last = Some(index + ch.len_utf8());
        }
        col = next;
    }
    first.zip(last).filter(|(start, end)| end > start)
}

fn plain_slice_columns(plain: &str, start_col: usize, end_col: usize) -> String {
    if end_col <= start_col {
        return String::new();
    }
    let mut out = String::new();
    let mut col = 0usize;
    for ch in plain.chars() {
        let width = plain_char_width(ch);
        let next = col + width;
        let overlaps = if width == 0 {
            col >= start_col && col < end_col
        } else {
            next > start_col && col < end_col
        };
        if overlaps {
            out.push(ch);
        }
        col = next;
    }
    out
}

/// 把 `text` 覆盖到 `line` 的可见列 `column`（等价 ref `compositeTuiLine` 的文本覆盖）。
/// 返回覆盖后的行与指示器在**纯文本**中的起始字节偏移（供 span 使用）。
fn overlay_text_at_column(line: &str, column: usize, text: &str) -> (String, usize) {
    let text_width = crate::display_width(text);
    let end_col = column + text_width;
    let bytes = line.as_bytes();
    let mut out = String::new();
    let mut plain_prefix = 0usize;
    let mut col = 0usize;
    let mut index = 0usize;
    while index < bytes.len() && col < column {
        if bytes[index] == 0x1b {
            let len = ansi_sequence_len(line, index);
            out.push_str(&line[index..index + len]);
            index += len;
            continue;
        }
        let Some(ch) = line[index..].chars().next() else {
            break;
        };
        let width = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        if col + width > column {
            let pad = column - col;
            out.push_str(&" ".repeat(pad));
            plain_prefix += pad;
            col = column;
            break;
        }
        out.push(ch);
        plain_prefix += ch.len_utf8();
        col += width;
        index += ch.len_utf8();
    }
    if col < column {
        let pad = column - col;
        out.push_str(&" ".repeat(pad));
        plain_prefix += pad;
    }
    out.push_str(text);
    // 跳过原行被覆盖的可见列。
    while index < bytes.len() && col < end_col {
        if bytes[index] == 0x1b {
            index += ansi_sequence_len(line, index);
            continue;
        }
        let Some(ch) = line[index..].chars().next() else {
            break;
        };
        col += unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        index += ch.len_utf8();
    }
    out.push_str(&line[index..]);
    (out, plain_prefix)
}

/// 在正文可见区最右一列画滚动条（ref `scroll-view.ts` 的 thumb 比例）。
fn draw_scrollbar(
    lines: &mut [String],
    spans: &mut [Vec<Span>],
    top: usize,
    document_len: usize,
    viewport_height: usize,
    cols: usize,
) {
    let column = cols - 1;
    let track_height = viewport_height.min(lines.len());
    if track_height == 0 {
        return;
    }
    // 滑块高度按比例（至少 1 行）：ref `Math.max(1, Math.round(viewport / content * viewport))`。
    let thumb = ((viewport_height * viewport_height) as f64 / document_len as f64).round() as usize;
    let thumb = thumb.clamp(1, track_height);
    let max_top = document_len.saturating_sub(viewport_height);
    let thumb_top = if max_top == 0 {
        0
    } else {
        ((top as f64 / max_top as f64) * (track_height - thumb) as f64).round() as usize
    };
    for row in 0..track_height {
        let Some(line) = lines.get_mut(row) else {
            continue;
        };
        let is_thumb = row >= thumb_top && row < thumb_top + thumb;
        let glyph = if is_thumb {
            SCROLLBAR_THUMB
        } else {
            SCROLLBAR_TRACK
        };
        // 覆盖最后一列（不足则补空格）；用 ANSI 感知覆盖，不能把转义序列拆坏。
        let (new_line, prefix_bytes) = overlay_text_at_column(line, column, &glyph.to_string());
        *line = new_line;
        // 滚动条用 dim 画（ref 的 `scrollbarTrackStyle`），滑块用普通前景。
        if let Some(line_spans) = spans.get_mut(row) {
            line_spans.push(Span::new(
                prefix_bytes,
                prefix_bytes + glyph.len_utf8(),
                if is_thumb {
                    LineStyle::default()
                } else {
                    LineStyle::default().dim()
                },
            ));
        }
    }
}

/// 取某一列上的 OSC 8 超链接 URL（ref `utils.ts:352-374` 的 `getOsc8LinkAtColumn`）。
///
/// 逐字节扫描：遇到 `ESC]8;params;url` 记录当前 URL（BEL 或 ST 结束），
/// 其余文本按可见宽度推进列号；命中列即返回当时生效的 URL。
#[must_use]
pub fn osc8_link_at_column(line: &str, column: usize) -> Option<String> {
    let mut active: Option<String> = None;
    let mut col = 0usize;
    let bytes = line.as_bytes();
    let mut index = 0usize;
    while index < bytes.len() {
        // OSC 8 起始：ESC ] 8 ;
        if bytes[index] == 0x1b
            && bytes.get(index + 1) == Some(&b']')
            && bytes.get(index + 2) == Some(&b'8')
        {
            let rest = &line[index + 3..];
            if let Some(end) = rest.find('\u{7}').or_else(|| rest.find("\u{1b}\\")) {
                let payload = &rest[..end];
                // `;params;url`：取最后一个分号之后的部分。
                let url = payload
                    .rsplit_once(';')
                    .map(|(_params, url)| url)
                    .unwrap_or("");
                active = (!url.is_empty()).then(|| url.to_string());
                let terminator = if rest[end..].starts_with('\u{7}') {
                    1
                } else {
                    2
                };
                index = index + 3 + end + terminator;
                continue;
            }
        }
        // 其余 ANSI 序列（CSI 等）跳过，不占列。
        if bytes[index] == 0x1b {
            let mut cursor = index + 1;
            if bytes.get(cursor) == Some(&b'[') {
                cursor += 1;
                while cursor < bytes.len() && !(0x40..=0x7e).contains(&bytes[cursor]) {
                    cursor += 1;
                }
                index = (cursor + 1).min(bytes.len());
                continue;
            }
            index += 1;
            continue;
        }
        // 普通字符：按可见宽度推进。
        let ch = line[index..].chars().next()?;
        let width = if ch == '\t' {
            3
        } else {
            unicode_width::UnicodeWidthChar::width(ch)
                .unwrap_or(0)
                .max(1)
        };
        if column >= col && column < col + width {
            return active;
        }
        col += width;
        index += ch.len_utf8();
    }
    None
}

/// 解析 SGR 鼠标序列（`ESC [ < b ; x ; y (M|m)`），返回 `(类别, 列, 行)`。
///
/// ref `tui-alt-screen.ts` 的 `parseSgrMouseEvent` / `parseWheelEvent`：
/// 按钮码 `64`/`65` 是滚轮上/下，`32` 是按住左键移动（drag），末字节 `m` 是抬起。
#[must_use]
pub fn parse_sgr_mouse(seq: &str) -> Option<(crate::MouseKind, usize, usize)> {
    let body = seq.strip_prefix("\u{1b}[<")?;
    let (body, release) = match body.strip_suffix('M') {
        Some(body) => (body, false),
        None => (body.strip_suffix('m')?, true),
    };
    let mut parts = body.split(';');
    let button: u32 = parts.next()?.parse().ok()?;
    let x: usize = parts.next()?.parse().ok()?;
    let y: usize = parts.next()?.parse().ok()?;
    // 1-based → 0-based。
    let (x, y) = (x.saturating_sub(1), y.saturating_sub(1));
    // 位含义（xterm SGR）：bit0-1 按键号、bit5(32) 拖动、bit6-7(64/128) 滚轮。
    let kind = if button & 64 != 0 {
        if button & 1 == 0 {
            crate::MouseKind::WheelUp
        } else {
            crate::MouseKind::WheelDown
        }
    } else if release {
        crate::MouseKind::Up
    } else if button & 32 != 0 {
        crate::MouseKind::Drag
    } else if button & 3 == 0 {
        crate::MouseKind::Down
    } else if button & 3 == 2 {
        crate::MouseKind::Right
    } else {
        return None;
    };
    Some((kind, x, y))
}

/// 进入 alt-screen 的终端序列（ref `tui-alt-screen.ts:61-64`）。
#[must_use]
pub fn enter_bytes() -> &'static str {
    // `?1049h` 进备用屏幕；`?7l` 关自动折行（视口自己排版）。
    "\u{1b}[?1049h\u{1b}[?7l\u{1b}[?1000h\u{1b}[?1002h\u{1b}[?1006h"
}

/// 退出 alt-screen 的终端序列（ref `:62-64`，顺序与进入相反）。
#[must_use]
pub fn exit_bytes() -> &'static str {
    "\u{1b}[?1006l\u{1b}[?1002l\u{1b}[?1000l\u{1b}[?7h\u{1b}[?1049l"
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(text: &str) -> TranscriptItem {
        TranscriptItem::User(text.to_string())
    }

    fn base(lines: &[&str]) -> StyledFrame {
        StyledFrame {
            lines: lines.iter().map(|line| (*line).to_string()).collect(),
            styles: vec![None; lines.len()],
            spans: vec![Vec::new(); lines.len()],
        }
    }

    /// OSC 8 链接定位（ref `getOsc8LinkAtColumn`）：列落在链接文字内才返回 URL。
    #[test]
    fn osc8_link_is_found_at_its_columns() {
        let line = "see \u{1b}]8;;https://example.com\u{7}docs\u{1b}]8;;\u{7} end";
        // "see " 占 0..4，链接文字 "docs" 占 4..8。
        assert_eq!(
            super::osc8_link_at_column(line, 5).as_deref(),
            Some("https://example.com")
        );
        assert_eq!(
            super::osc8_link_at_column(line, 0),
            None,
            "链接之外不应命中"
        );
        assert_eq!(super::osc8_link_at_column(line, 9), None);
        // ST 结尾（`ESC \\`）同样识别。
        let st = "\u{1b}]8;;https://a.b\u{1b}\\x\u{1b}]8;;\u{1b}\\";
        assert_eq!(
            super::osc8_link_at_column(st, 0).as_deref(),
            Some("https://a.b")
        );
    }

    /// 图片被滚出视口顶部一部分时，序列行要按隐藏行重画（ref `cropKittyImageLine` 的用法）。
    #[test]
    fn scrolled_image_is_cropped_to_the_visible_part() {
        use crate::image::KittyImageMetadata;
        // 能力检测走环境变量覆盖，避免依赖真实终端。
        std::env::set_var("PI_IMAGE_PROTOCOL", "kitty");
        crate::image::register_kitty_metadata(KittyImageMetadata {
            image_id: 91,
            columns: 2,
            rows: 4,
            width_px: 40,
            height_px: 40,
            transmission_generation: 0,
        });
        let mut doc: Vec<String> = (0..10).map(|index| format!("l{index}")).collect();
        // 图片占第 2..6 行（序列在第 2 行，其余为空行）。
        doc[2] = "\u{1b}_Ga=T,f=100,q=2,i=91,c=2,r=4;XX\u{1b}\\".to_string();
        for line in doc.iter_mut().skip(3).take(3) {
            *line = String::new();
        }
        for index in 0..5 {
            doc.push(format!("chrome{index}"));
        }
        let refs: Vec<&str> = doc.iter().map(String::as_str).collect();
        let mut alt = AltScreen {
            scrollbar: false,
            ..AltScreen::default()
        };
        // 滚到第 3 行：图片的第 1 行被隐藏，第 0 个可见行应是裁剪后的序列。
        alt.document_len = 10;
        alt.viewport_height = 8;
        alt.scroll_top = 3;
        alt.following = false;
        let frame = compose(base(&refs), &[], &[(2, 4)], None, &[], 12, 20, 5, &alt);
        let first = &frame.frame.lines[0];
        assert!(
            first.contains("y=10,h=30,r=3"),
            "滚动后应把图片裁剪成可见的 3 行：{first:?}"
        );
        std::env::remove_var("PI_IMAGE_PROTOCOL");
    }

    /// 双击选词（`/`、`-` 视为连接符）；三击选整行；单击是字符。
    #[test]
    fn double_click_selects_a_word_and_triple_click_a_line() {
        let mut alt = AltScreen {
            document: vec!["see src/main.rs and kebab-case here".to_string()],
            ..AltScreen::default()
        };
        // 单击（首击）落在 `src/main.rs` 中间。
        alt.press_selection(0, 5);
        assert_eq!(alt.granularity, SelectionGranularity::Character);
        // 双击同一词 ⇒ 跨 `/` 合并到 `src/main`（`.` 不可选，ref 的 `canJoin` 同样在此截断）。
        alt.press_selection(0, 5);
        assert_eq!(alt.granularity, SelectionGranularity::Word);
        assert_eq!(
            alt.selection_text().as_deref(),
            Some("src/main"),
            "双击应跨 `/` 连接符合并"
        );
        // 三击 ⇒ 整行。
        alt.press_selection(0, 5);
        assert_eq!(alt.granularity, SelectionGranularity::Line);
        assert_eq!(
            alt.selection_text().as_deref(),
            Some("see src/main.rs and kebab-case here")
        );
        // `-` 连接符同样整体选中（`kebab-case`，列 20..30）。
        assert_eq!(alt.word_range(0, 22), Some((20, 30)));
    }

    /// 词/行级选择拖动：以按下时的范围为基准重算（ref `updateSelectionFocus`）。
    #[test]
    fn word_selection_drag_extends_by_words() {
        let mut alt = AltScreen {
            document: vec!["alpha beta gamma".to_string(), "delta".to_string()],
            ..AltScreen::default()
        };
        alt.press_selection(0, 1); // 第一次点 beta?（col 1 在 alpha 内）
        alt.press_selection(0, 1); // 双击 ⇒ alpha
        assert_eq!(alt.selection_text().as_deref(), Some("alpha"));
        // 拖到第二行 ⇒ 起点保持 alpha，终点按行级语义到行尾。
        alt.drag_selection_at(1, 3);
        let text = alt.selection_text().unwrap_or_default();
        assert!(
            text.starts_with("alpha"),
            "拖动后起点应保持初选词：{text:?}"
        );
        assert!(text.contains("delta"), "拖动后应包含目标行：{text:?}");
    }

    /// 滚动条几何与拖动映射：点滑块外先跳位，拖动按比例映射。
    #[test]
    fn scrollbar_drag_maps_pointer_to_scroll_position() {
        // 内容 100 行、视口 10 行 ⇒ 滑块 1 行、轨道 9 行。
        assert_eq!(super::scrollbar_geometry(0, 100, 10), Some((0, 1)));
        assert_eq!(super::scrollbar_geometry(90, 100, 10), Some((9, 1)));
        let mut alt = AltScreen {
            document_len: 100,
            viewport_height: 10,
            ..AltScreen::default()
        };
        alt.scroll_to_top();
        // 拖到轨道最底部（grab=0）⇒ 滚到末尾。
        alt.scrollbar_drag_to(9, 0, 10);
        assert_eq!(alt.effective_top(), 90);
        // 拖到中间 ⇒ 一半附近。
        alt.scrollbar_drag_to(4, 0, 10);
        assert!(
            (35..=55).contains(&alt.effective_top()),
            "实际 {}",
            alt.effective_top()
        );
    }

    /// SGR 鼠标序列解析（ref `parseSgrMouseEvent` / `parseWheelEvent`）。
    #[test]
    fn sgr_mouse_sequences_parse_to_kinds() {
        assert_eq!(
            parse_sgr_mouse("\u{1b}[<0;10;5M"),
            Some((crate::MouseKind::Down, 9, 4))
        );
        assert_eq!(
            parse_sgr_mouse("\u{1b}[<32;11;6M"),
            Some((crate::MouseKind::Drag, 10, 5))
        );
        assert_eq!(
            parse_sgr_mouse("\u{1b}[<0;10;5m"),
            Some((crate::MouseKind::Up, 9, 4))
        );
        assert_eq!(
            parse_sgr_mouse("\u{1b}[<64;10;5M"),
            Some((crate::MouseKind::WheelUp, 9, 4))
        );
        assert_eq!(
            parse_sgr_mouse("\u{1b}[<65;10;5M"),
            Some((crate::MouseKind::WheelDown, 9, 4))
        );
        // 非 SGR 鼠标序列不认。
        assert_eq!(parse_sgr_mouse("\u{1b}[A"), None);
    }

    /// 选择文本：单行取一段，多行逐行拼接、行尾空格裁掉。
    #[test]
    fn selection_text_spans_rows() {
        let mut alt = AltScreen {
            document: vec![
                "alpha beta".to_string(),
                "gamma delta".to_string(),
                "omega".to_string(),
            ],
            ..AltScreen::default()
        };
        alt.begin_selection(0, 6);
        alt.drag_selection(1, 5);
        assert_eq!(alt.selection_text().as_deref(), Some("beta\ngamma"));
        // 同格 ⇒ 空选择（`None`）。
        alt.begin_selection(2, 1);
        alt.drag_selection(2, 1);
        assert_eq!(alt.selection_text(), None);
        // 反方向拖动同样成立（规范化 bounds）。
        alt.begin_selection(1, 5);
        alt.drag_selection(0, 6);
        assert_eq!(alt.selection_text().as_deref(), Some("beta\ngamma"));
    }

    /// 滚轮：一次 5 行（ref `ALT_WHEEL_SCROLL_MULTIPLIER`）。
    #[test]
    fn wheel_scrolls_five_lines() {
        let mut alt = AltScreen {
            document_len: 100,
            viewport_height: 10,
            ..AltScreen::default()
        };
        alt.scroll_to_bottom();
        assert_eq!(alt.effective_top(), 90);
        alt.scroll_by(-5);
        assert_eq!(alt.effective_top(), 85);
    }

    /// 跟随末尾：正文超出视口时显示**最后** `viewport` 行，dock 贴底。
    #[test]
    fn follow_end_shows_the_tail_and_keeps_the_dock() {
        // 10 行正文 + 5 行 chrome（编辑器 3 + 页脚 2）。
        let mut lines: Vec<String> = (0..10).map(|index| format!("line{index}")).collect();
        for index in 0..5 {
            lines.push(format!("chrome{index}"));
        }
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        let alt = AltScreen {
            scrollbar: false,
            ..AltScreen::default()
        };
        let frame = compose(base(&refs), &[], &[], None, &[], 8, 20, 5, &alt);
        assert_eq!(frame.viewport_height, 3);
        assert_eq!(frame.document_len, 10);
        // 视口 = line7..line9，然后 chrome0..chrome4。
        assert_eq!(frame.frame.lines[0], "line7");
        assert_eq!(frame.frame.lines[2], "line9");
        assert_eq!(frame.frame.lines[3], "chrome0");
        assert_eq!(frame.frame.lines.len(), 8);
    }

    /// 向上滚动后显示前面的行，且不再跟随末尾。
    #[test]
    fn scrolling_up_leaves_follow_mode() {
        let mut lines: Vec<String> = (0..10).map(|index| format!("line{index}")).collect();
        for index in 0..5 {
            lines.push(format!("chrome{index}"));
        }
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        let mut alt = AltScreen {
            document_len: 10,
            viewport_height: 3,
            scrollbar: false,
            ..AltScreen::default()
        };
        alt.scroll_by(-2);
        assert!(!alt.following);
        let frame = compose(base(&refs), &[], &[], None, &[], 8, 20, 5, &alt);
        assert_eq!(frame.frame.lines[0], "line5");
        alt.scroll_to_bottom();
        assert!(alt.following);
    }

    /// 跳到上/下一条提示（user 消息）。
    #[test]
    fn prompt_jumps_move_between_user_messages() {
        let items = vec![
            item("q1"),
            TranscriptItem::Assistant("a1".to_string()),
            item("q2"),
        ];
        // 条目起始行：0 / 1 / 5
        let starts = vec![0usize, 1, 5];
        let mut lines: Vec<String> = (0..10).map(|index| format!("l{index}")).collect();
        for index in 0..5 {
            lines.push(format!("chrome{index}"));
        }
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        let alt = AltScreen {
            scrollbar: false,
            ..AltScreen::default()
        };
        let frame = compose(base(&refs), &starts, &[], None, &items, 8, 20, 5, &alt);
        assert_eq!(frame.prompt_lines, vec![0, 5]);
        let mut alt = AltScreen {
            document_len: frame.document_len,
            viewport_height: frame.viewport_height,
            prompt_lines: frame.prompt_lines.clone(),
            scrollbar: false,
            ..AltScreen::default()
        };
        alt.scroll_to_top();
        alt.scroll_to_prompt(true);
        assert_eq!(alt.scroll_top, 5);
        alt.scroll_to_prompt(false);
        assert_eq!(alt.scroll_top, 0);
    }

    /// 回到底部指示器：上滚后居中覆盖视口末行、可命中，回底后消失（ref `:1623-1645`）。
    #[test]
    fn scroll_to_end_indicator_is_clickable_and_hides_at_end() {
        let lines: Vec<String> = (0..10)
            .map(|index| format!("line{index}"))
            .chain((0..5).map(|index| format!("chrome{index}")))
            .collect();
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        let mut alt = AltScreen {
            scrollbar: false,
            scroll_to_end_indicator: Some(" ↓ Jump to latest message · End ".to_string()),
            scroll_to_end_style: LineStyle::bg((10, 20, 30)),
            ..AltScreen::default()
        };
        let frame = compose(base(&refs), &[], &[], None, &[], 8, 50, 5, &alt);
        assert!(
            frame.scroll_to_end_rect.is_none(),
            "在底部时不应显示回到底部指示器"
        );
        assert!(
            !frame
                .frame
                .lines
                .iter()
                .any(|line| line.contains("Jump to latest message")),
            "在底部时不应画出指示器文本：{:?}",
            frame.frame.lines
        );
        alt.document_len = frame.document_len;
        alt.viewport_height = frame.viewport_height;
        alt.scroll_by(-2);
        assert!(!alt.following, "上滚后应停止跟随末尾");

        let frame = compose(base(&refs), &[], &[], None, &[], 8, 50, 5, &alt);
        let (row, column, width) = frame
            .scroll_to_end_rect
            .expect("上滚后应绘制回到底部指示器");
        assert_eq!(row, 2, "应位于视口最后一行");
        assert!(
            frame.frame.lines[row].contains("Jump to latest message"),
            "指示器文本应覆盖在末行：{:?}",
            frame.frame.lines[row]
        );
        let centered = (50 - width) / 2;
        assert_eq!(column, centered, "应水平居中");
        assert!(
            frame.frame.spans[row].iter().any(|span| {
                span.style.bg == Some((10, 20, 30))
                    && span.start == column
                    && span.end == column + " ↓ Jump to latest message · End ".len()
            }),
            "指示器应带有 selectedBg 样式 span"
        );
        alt.scroll_to_end_rect = frame.scroll_to_end_rect;
        assert!(alt.scroll_to_end_indicator_hit(column, row));
        assert!(!alt.scroll_to_end_indicator_hit(column.saturating_sub(1), row));
        assert!(!alt.scroll_to_end_indicator_hit(column, row.saturating_sub(1)));

        alt.scroll_to_bottom();
        let frame = compose(base(&refs), &[], &[], None, &[], 8, 50, 5, &alt);
        assert!(frame.scroll_to_end_rect.is_none(), "回到底部后应隐藏指示器");
        assert!(
            !frame
                .frame
                .lines
                .iter()
                .any(|line| line.contains("Jump to latest message")),
            "回到底部后不应再显示指示器文本"
        );
    }

    /// 搜索：大小写不敏感、命中计数与下一个/上一个循环。
    #[test]
    fn search_finds_matches_and_cycles() {
        let document: Vec<String> = vec![
            "hello World".to_string(),
            "nothing".to_string(),
            "world again".to_string(),
        ];
        let mut alt = AltScreen::default();
        alt.toggle_search();
        for ch in "world".chars() {
            alt.search_push(ch, &document);
        }
        assert_eq!(alt.search_status(), Some((1, 2)));
        assert_eq!(alt.search.as_ref().map(|s| s.matches.len()), Some(2));
        alt.search_step(true);
        assert_eq!(alt.search_status(), Some((2, 2)));
        alt.search_step(true);
        assert_eq!(alt.search_status(), Some((1, 2)), "命中循环回绕");
        alt.search_step(false);
        assert_eq!(alt.search_status(), Some((2, 2)));
        alt.close_search();
        assert!(alt.search.is_none());
    }

    /// 视口裁剪时搜索高亮只落在可见行。
    #[test]
    fn search_highlight_only_on_visible_rows() {
        let items = vec![item("q")];
        let mut lines: Vec<String> = vec!["match here".to_string()];
        for index in 1..10 {
            lines.push(format!("l{index}"));
        }
        for index in 0..5 {
            lines.push(format!("chrome{index}"));
        }
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        let mut alt = AltScreen {
            scrollbar: false,
            ..AltScreen::default()
        };
        alt.toggle_search();
        let document: Vec<String> = refs[..10].iter().map(|s| (*s).to_string()).collect();
        for ch in "match".chars() {
            alt.search_push(ch, &document);
        }
        // 跟随末尾 ⇒ 第 0 行不可见，因此不应有高亮。
        let frame = compose(base(&refs), &[0], &[], None, &items, 8, 20, 5, &alt);
        assert!(
            frame.frame.spans.iter().all(|spans| spans
                .iter()
                .all(|span| !span.style.underline && !span.style.inverse)),
            "不可见行不应有搜索高亮"
        );
    }
}
