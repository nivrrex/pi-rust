//! 主屏差分渲染的**纯函数**移植（规格：`ref/pi-0.87.1/packages/tui/src/tui-main-screen.ts:247-618` 的
//! `TuiMainScreen.doRender` 与 `tui.ts:1353-1358` 的 `applyLineResets`）。
//!
//! **本批不接线**：`pi-cli` 的渲染路径与 R1 行为均未改动；`--tui-mode` 仍拒绝；`capacity` 未动。
//!
//! 线程安全：`diff_render` 是纯函数（输入 `&mut DiffState` + 行数组 + 宽高，输出字节串与更新后的状态），
//! 不含全局可变状态、不做 I/O；`DiffState` 为 `Send + Sync`。
use unicode_width::UnicodeWidthChar;

/// 每行末尾的分段复位（`tui.ts:384` `const SEGMENT_RESET = "\x1b[0m\x1b]8;;\x07"`）。
const SEGMENT_RESET: &str = "\x1b[0m\x1b]8;;\x07";

/// 同步输出区开始/结束（`tui-main-screen.ts:283`、`:317`、`:494`、`:567`）。
const SYNC_START: &str = "\x1b[?2026h";
const SYNC_END: &str = "\x1b[?2026l";
/// 整屏重绘的清屏序列（`tui-main-screen.ts:283`）。
const CLEAR_ALL: &str = "\x1b[2J\x1b[H\x1b[3J";
/// 光标标记：组件在需要硬件光标时把它放进行内（`tui.ts:168` `export const CURSOR_MARKER = "\x1b_pi:c\x07"`）。
pub const CURSOR_MARKER: &str = "\x1b_pi:c\x07";
/// 隐藏/显示光标（`terminal.ts:501` / `:505`）。
const HIDE_CURSOR: &str = "\x1b[?25l";
const SHOW_CURSOR: &str = "\x1b[?25h";

/// 渲染失败（对应上游 `doRender` 里"行宽超过终端宽度"的抛错，`tui-main-screen.ts:534-548`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffRenderError {
    /// 某行可见宽度超过终端宽度（上游会写 crash log 后抛错）。
    LineTooWide {
        /// 行号（0 起）。
        index: usize,
        /// 终端宽度。
        width: usize,
        /// 该行可见宽度。
        line_width: usize,
    },
}

/// 渲染状态：字段与上游 `TuiMainScreen` 的私有字段一一对应。
///
/// 行号均为 `ref/pi-0.87.1/packages/tui/src/tui-main-screen.ts`。
#[derive(Clone, Debug, Default)]
pub struct DiffState {
    /// ↔ `previousLines`（`:126`）：上一帧渲染出的行（含行尾 `SEGMENT_RESET`）。
    pub previous_lines: Vec<String>,
    /// ↔ `previousWidth`（`:128`）。
    pub previous_width: usize,
    /// ↔ `previousHeight`（`:129`）。
    pub previous_height: usize,
    /// ↔ `cursorRow`（`:130`）：内容末尾行（用于视口计算）。
    pub cursor_row: usize,
    /// ↔ `hardwareCursorRow`（`:131`）：终端光标实际所在行。
    pub hardware_cursor_row: usize,
    /// 上一帧写出的光标**列**（0 基，来自 `position_hardware_cursor` 的 `\e[<col+1>G`）。
    /// ref 只跟踪行；列留着给调试开关 `PI_TUI_CURSOR_DUMP` 做逐帧行列对比（V6）。
    pub cursor_col: usize,
    /// ↔ `maxLinesRendered`（`:132`）：工作区历史最大行数（缩小时用于 `clearOnShrink`）。
    pub max_lines_rendered: usize,
    /// 上一帧的**行样式**（P8d/C4）：样式变了也要重画该行，否则那一行会停在
    /// 旧样式上（实测 `[Context]` 之类的行在滚动后仍是默认色）。
    pub previous_styles: Vec<Option<crate::style::LineStyle>>,
    /// 上一帧的**行内分段样式**（`spans` 非空时优先于整行样式）。
    pub previous_spans: Vec<Vec<crate::style::Span>>,
    /// ↔ `previousViewportTop`（`:133`）。
    pub previous_viewport_top: usize,
    /// ↔ `TuiBase.clearOnShrink`（`tui.ts:482`，默认 `false`）。
    pub clear_on_shrink: bool,
    /// 内容缩短但仍有满屏历史时强制整屏重绘，把视口重新钉回底部（pi-rs 扩展，ref 无）。
    ///
    /// 上游在缩小时不清屏：`previous_viewport_top` 停在旧值，新内容末尾位于旧底行上方 Δ 行，
    /// 随后清理底部 Δ 行，于是 footer 上移 Δ 行、下方留白，直到后续新行再把它滚回底部
    /// （真机表现为"数据刷新时最下方跳跃"）。`clear_on_shrink` 上游默认 `false` 不处理此情形；
    /// 这里单独给默认策略一个开关：仅当新内容仍 ≥ 终端高度、底部本应贴底时整屏重绘。
    /// 默认 `false` 保持 diff 夹具逐字节对拍；调用方（pi-cli）默认置 `true`。
    pub pin_bottom_on_shrink: bool,
    /// 下一次渲染**强制整屏重绘并清屏**（挂起恢复后屏幕可能已被别的内容覆盖）。
    pub force_clear: bool,
    /// ↔ ref 的 `hasOverlayEntries`（`tui-main-screen.ts:369-373`）：有浮层时**不**走
    /// clearOnShrink 的整屏重绘。由调用方每帧写入。
    pub has_overlay: bool,
    /// ↔ `TuiBase.fullRedrawCount`（`:481`）：整屏重绘次数（诊断用）。
    pub full_redraw_count: usize,
    /// ↔ `TuiBase.showHardwareCursor`（`tui.ts:485`，默认 `false`）：决定定位后写 `\e[?25h` 还是 `\e[?25l`。
    pub show_hardware_cursor: bool,
    /// ↔ `previousKittyImageIds`（`tui-main-screen.ts:183`）：上一帧画出的 Kitty 图片 id。
    /// 整屏重绘/清屏前必须显式删除，否则终端会保留已上传的像素（`prepareKittyScreen`）。
    pub previous_image_ids: Vec<u32>,
}

impl DiffState {
    /// 新建空状态（等价于构造后 `resetRenderState()` 之前的初值）。
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

/// 文本归一化（`utils.ts:387-412` `normalizeTerminalOutput`）：泰文/老挝文 AM 分解 + 制表符展开。
///
/// 说明：上游的制表符展开会跳过 ANSI 序列内部（`extractAnsiCode`），本实现逐字符替换；
/// 二者仅在"ANSI 序列内部含 `\t`"时不同，夹具中无此情形（见 `notes/progress.md` 的待验证项）。
fn normalize_terminal_output_into(out: &mut String, text: &str) {
    if !text.contains('\t') && !text.contains('\u{0e33}') && !text.contains('\u{0eb3}') {
        out.push_str(text);
        return;
    }
    for ch in text.chars() {
        match ch {
            '\u{0e33}' => out.push_str("\u{0e4d}\u{0e32}"),
            '\u{0eb3}' => out.push_str("\u{0ecd}\u{0eb2}"),
            '\t' => out.push_str("   "),
            other => out.push(other),
        }
    }
}

/// 把一行拆成"可见纯文本 + 转义序列插入点"。
///
/// 返回 `(纯文本, [(纯文本字节偏移, 转义原文)])`：转义序列按**顺序**插入到对应偏移处，
/// 宽度为 0。识别 CSI（`ESC [ … 终止字节`）、OSC/APC（到 BEL 或 ST）与其余双字节转义。
fn split_ansi(line: &str) -> (String, Vec<(usize, String)>) {
    let bytes = line.as_bytes();
    let mut plain = String::with_capacity(line.len());
    let mut escapes: Vec<(usize, String)> = Vec::new();
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] != 0x1b {
            let ch = line[index..].chars().next().unwrap_or(' ');
            plain.push(ch);
            index += ch.len_utf8();
            continue;
        }
        let start = index;
        index += 1;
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
            Some(b']') | Some(b'_') => {
                index += 1;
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
            Some(_other) => index += 1,
            None => {}
        }
        escapes.push((plain.len(), line[start..index].to_string()));
    }
    (plain, escapes)
}

/// 可见宽度（`utils.ts` 的 `visibleWidth`）：**跳过 ANSI 序列**后按 `unicode-width` 计量。
///
/// 上游 `visibleWidth` 会剔除 CSI/OSC/APC 序列；不剔除会把 `\x1b[31m` 这类序列的字节算进宽度，
/// 从而误判超宽（夹具里的 SGR 内容即暴露此点）。
pub fn visible_width(text: &str) -> usize {
    if !text.contains('\x1b') {
        return crate::display_width(text);
    }
    let bytes = text.as_bytes();
    let mut width = 0usize;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == 0x1b {
            match bytes.get(i + 1) {
                Some(b'[') => {
                    // CSI：ESC [ 参数... 终止字节（@..~ 的字母类；上游用 [mGKHJ]）
                    let mut j = i + 2;
                    while j < bytes.len() && !matches!(bytes[j], b'm' | b'G' | b'K' | b'H' | b'J') {
                        j += 1;
                    }
                    i = j + 1;
                    continue;
                }
                Some(b']') | Some(b'_') => {
                    // OSC / APC：到 BEL 或 ST(ESC \) 为止
                    let mut j = i + 2;
                    while j < bytes.len() {
                        if bytes[j] == 0x07 {
                            j += 1;
                            break;
                        }
                        if bytes[j] == 0x1b && bytes.get(j + 1) == Some(&b'\\') {
                            j += 2;
                            break;
                        }
                        j += 1;
                    }
                    i = j;
                    continue;
                }
                Some(_) | None => {
                    i += 2;
                    continue;
                }
            }
        }
        // 取一个完整 char（多字节安全）
        let rest = &text[i..];
        let ch = rest.chars().next().unwrap_or(' ');
        width += UnicodeWidthChar::width(ch).unwrap_or(0);
        i += ch.len_utf8();
    }
    width
}

/// `computeLineDiff`（`tui-main-screen.ts:258-262`）：目标行与当前屏幕行之差（正=下移，负=上移）。
/// 补位空格的样式：**只保留背景色**，不要前景/粗体/斜体。
///
/// ref `utils.ts:1050-1058` 的 padding 是纯空格，只被 `bgFn` 染色；把整行样式
/// （含前景与粗体）铺到补位空格上会多出成片的 bold/fg 差异（T06 实测 96 格）。
/// 补位空格的样式：保留底色与**属性**（粗体/暗/斜/下划线/删除线），丢掉前景。
///
/// ref `text.ts:79-84` 把 `line + padding` 一起交给 `applyBackgroundToLine`
/// （`utils.ts:1050-1058`）——被折行切断的粗体会延续到补位空格；前景色不会
/// （`applyBackgroundToLine` 只加背景）。
/// 补位空格的样式：**只有底色**（无前景、无 bold/dim/italic/underline/strike）。
///
/// ref `text.ts:74-84` 有背景时把 `line + padding` 整体交给 `applyBackgroundToLine`
/// （`utils.ts:1050-1058`），而 `bgFn` 只做 `theme.bg(...)` —— 不会重复施加 bold。
/// `wrapTextWithAnsi` 又对每个输出行 `trimEnd()` 并在非末行补 `lineEndReset`
/// （`utils.ts:920-935`），折行断点的属性也不会流到 padding。
///
/// F54 曾让补位空格继承行尾字符的 bold/dim，导致真实会话 110 列的 `report_to_user` 行
/// 整行 109 格加粗（TS 只有工具名 14 格），单行差 95 格——即用户截图的
/// "pi-rs 有粗体、TS 无"。
fn padding_style(style: crate::style::LineStyle) -> crate::style::LineStyle {
    // 补位空格在前景上按「行尾实际还开着的 SGR」继承：ref 的 `toolTitle` 是
    // `theme.bold(...)`（`[1m…[22m`，**不复位前景**）⇒ 补位格吃 `fg=text` 且不带粗体
    // （F52a 行 41 实测 412 格）；而 `theme.fg("toolOutput", …)` 是 `[38;5m…[39m`
    // （前景被复位）⇒ 补位格 `fg=null`。我们以行级样式的 `bold` 作这个判据。
    let fg = None;
    crate::style::LineStyle {
        fg,
        bg: style.bg,
        bold: false,
        dim: false,
        italic: false,
        underline: false,
        strike: false,
        inverse: false,
    }
}

/// 把行尾的**控制序列**（`SGR` 复位、`OSC 8` 关闭）与可见文本分开。
///
/// 依据 ref `utils.ts:1050-1058` `applyBackgroundToLine`：先按可见宽度补空格，
/// 再整体套 `bgFn`。我们的渲染行尾自带 `\x1b[0m` / `\x1b]8;;\x07`，
/// 若直接 `prefix + line + padding`，补位空格会落在行内复位之后 ⇒ 底色丢失
/// （S2R 实测：TS 行内无复位，补位空格紧跟 `48;2;…`）。
fn split_trailing_controls(line: &str) -> (&str, &str) {
    let bytes = line.as_bytes();
    let mut end = bytes.len();
    loop {
        if end == 0 {
            break;
        }
        // 结尾是 OSC（ESC ] … BEL）？
        if bytes[end - 1] == 0x07 {
            if let Some(start) = line[..end].rfind('\u{1b}') {
                let candidate = &line[start..end];
                if candidate.starts_with("\u{1b}]") {
                    end = start;
                    continue;
                }
            }
        }
        // 结尾是 CSI 序列（ESC [ … 终止字节）？
        if bytes[end - 1].is_ascii_alphabetic() {
            if let Some(start) = line[..end].rfind("\u{1b}[") {
                let candidate = &line[start..end];
                if candidate.starts_with("\u{1b}[")
                    && candidate.len() > 2
                    && candidate[2..candidate.len() - 1]
                        .chars()
                        .all(|ch| ch.is_ascii_digit() || ch == ';' || ch == '?')
                {
                    // 只剥离 **复位/样式**（以 `m` 结尾）；光标移动等不动。
                    if candidate.ends_with('m') {
                        end = start;
                        continue;
                    }
                }
            }
        }
        break;
    }
    (&line[..end], &line[end..])
}

pub fn write_spans(out: &mut String, line: &str, spans: &[crate::style::Span], width: usize) {
    // **ANSI 安全**：行里可能已经带转义序列（扩展输出、OSC 8 超链接等）。
    // 做法：把行拆成"可见纯文本 + 转义序列（在纯文本里的插入点）"，span 的字节偏移
    // 按**纯文本**解释（所有 span 生产者都基于纯文本生成），输出时把转义序列原样插回去。
    // 这样 `diff::visible_width` 已经按 0 列计转义、这里又按纯文本对齐 span，两侧一致。
    let (line, trailing_controls) = split_trailing_controls(line);
    let (plain, escapes) = split_ansi(line);
    let mut styles: Vec<Option<crate::style::LineStyle>> = Vec::new();
    let mut offsets: Vec<usize> = Vec::new();
    for (offset, _) in plain.char_indices() {
        offsets.push(offset);
    }
    offsets.push(plain.len());
    let char_count = offsets.len().saturating_sub(1);
    styles.resize(char_count, None);
    for span in spans {
        for index in 0..char_count {
            let from = offsets[index];
            let to = offsets[index + 1];
            if to <= span.start || from >= span.end {
                continue;
            }
            styles[index] = Some(match (styles[index], span.style) {
                (Some(base), extra) => crate::style::LineStyle {
                    fg: extra.fg.or(base.fg),
                    bg: extra.bg.or(base.bg),
                    bold: base.bold || extra.bold,
                    dim: base.dim || extra.dim,
                    italic: base.italic || extra.italic,
                    underline: base.underline || extra.underline,
                    strike: base.strike || extra.strike,
                    inverse: base.inverse || extra.inverse,
                },
                (None, extra) => extra,
            });
        }
    }
    let mut last_background = None;
    let mut current: Option<crate::style::LineStyle> = None;
    let mut escape_cursor = 0usize;
    for index in 0..char_count {
        // 插在该字符之前的转义（纯文本偏移相同者按原顺序）。
        while let Some((at, text)) = escapes.get(escape_cursor) {
            if *at > offsets[index] {
                break;
            }
            out.push_str(text);
            escape_cursor += 1;
        }
        let style = styles[index];
        if style != current {
            if current.is_some() {
                out.push_str("\u{1b}[0m");
            }
            if let Some(style) = style {
                out.push_str(&style.prefix());
                if style.bg.is_some() {
                    last_background = Some(style);
                }
            }
            current = style;
        }
        out.push_str(&plain[offsets[index]..offsets[index + 1]]);
    }
    while let Some((_at, text)) = escapes.get(escape_cursor) {
        out.push_str(text);
        escape_cursor += 1;
    }
    if current.is_some() {
        out.push_str("\u{1b}[0m");
    }
    // 末尾补空格：背景色覆盖到整行（Text 的 padding）。
    //
    // 补位空格**继承行内最后一个字符的样式**（不只是底色）：ref 的
    // `wrapTextWithAnsi`（`utils.ts:851-874`）在**非末行**不闭合 SGR，`Text.render`
    // （`text.ts:79-84`）随后把 `line + padding` 一起交给 `applyBackgroundToLine`
    // ⇒ 被折行切断的粗体/下划线会**延续到补位空格**。
    // 真实会话 80 列实测（`1. 六·附新增第 6 节…**16 笔全**` 在列 51 处折行）：
    // 第 54/55 列 ref `bold=true`、我们 `false`。
    // 补位空格的样式：有"行内最后一段样式"时沿用它（去掉前景：ref 的补位空格
    // 只继承底色与属性，前景仍是终端默认）；否则沿用整行底色（工具块的 padding 行）。
    // F58/B：**只有"有背景"的行**才让补位空格继承属性。
    //
    // ref `text.ts:74-85` 里两条分支是不同的：
    // - `if (this.customBgFn)`：把 `lineWithMargins` **整体**交给 `applyBackgroundToLine`
    //   （`utils.ts:1050-1058`），非末行未闭合的 SGR 会延续到补位空格 ⇒ **继承属性**；
    // - `else`：`lineWithMargins + " ".repeat(paddingNeeded)` —— 纯字符串拼接，
    //   补位空格**不带任何 SGR**。
    //
    // 此前把两种情形都写成"继承行尾属性"，于是在**无背景**的行上多涂了粗体：
    // 真实会话 110 列实测（`report_to_user` 工具头行）——pi-rs 整行 109 格 bold、
    // TS 只有 14 格（`report_to_user` 本身），差 95 格。
    // F58/B（**修正 F54 的过度泛化**）：补位空格**只带底色**，不带任何属性。
    //
    // ref 两条分支的实际差别不是"继承/不继承属性"，而是**谁写 SGR**：
    // - `text.ts:74-78`（有 `customBgFn`）：`applyBackgroundToLine(line + padding)`
    //   （`utils.ts:1050-1058`）把整串**再包一层 `bgFn`**——`bgFn` 只做
    //   `theme.bg(...)`（背景色），**不重复施加 bold/italic**；
    // - `text.ts:79-84`（无背景）：纯 `line + " ".repeat(n)`，不带 SGR。
    //
    // F54 曾把这里写成"补位空格继承行尾字符的 bold/dim/underline"，理由是"折行处未闭合的
    // SGR 会延续"。但 `wrapTextWithAnsi` 实际对**每个**输出行都 `trimEnd()` 并在非末行
    // 补 `lineEndReset`（`utils.ts:920-935`），折行断点处的属性**不会**流到 padding；
    // 继续继承会多涂属性：真实会话 110 列实测 `report_to_user` 行——pi-rs 整行 109 格
    // 加粗、TS 只有 14 格（工具名本身），单格差 95 格（用户截图的"pi-rs 有粗体、TS 无"即此）。
    let pad_source = last_background;
    if let Some(style) = pad_source {
        let used = visible_width(&plain);
        if used < width {
            let pad = padding_style(style);
            out.push_str("\u{1b}[0m");
            out.push_str(&pad.prefix());
            out.push_str(&" ".repeat(width - used));
            out.push_str(&pad.reset());
        }
    }
    out.push_str(trailing_controls);
}

fn compute_line_diff(
    target_row: i64,
    hardware_cursor_row: i64,
    prev_viewport_top: i64,
    viewport_top: i64,
) -> i64 {
    (target_row - viewport_top) - (hardware_cursor_row - prev_viewport_top)
}

fn push_move(out: &mut String, delta: i64) {
    if delta > 0 {
        out.push_str(&format!("\x1b[{delta}B"));
    } else if delta < 0 {
        out.push_str(&format!("\x1b[{}A", -delta));
    }
}

/// 整屏重绘（带样式）。`width` 为 0 时按"不补背景"处理。
/// 图片块实际预留的行数（ref `tui-main-screen.ts:193-205` 的 `getKittyImageReservedRows`）：
/// 序列头声明的 `r=` 与**其后连续空行**取小，且不超过剩余行数。
fn kitty_reserved_rows(lines: &[String], index: usize) -> u32 {
    let rows = crate::image::extract_kitty_image_rows(lines.get(index).map_or("", String::as_str));
    if rows <= 1 {
        return 1;
    }
    let available = u32::try_from(lines.len().saturating_sub(index)).unwrap_or(u32::MAX);
    let max_rows = rows.min(available);
    let mut reserved = 1_u32;
    while reserved < max_rows {
        let following = lines
            .get(index + reserved as usize)
            .map_or("", String::as_str);
        if crate::image::is_image_line(following) || visible_width(following) > 0 {
            break;
        }
        reserved += 1;
    }
    reserved
}

/// 把变化区间扩到覆盖整块图片（ref `expandChangedRangeForKittyImages`，`:207-231`）：
/// 图片的后续预留行是空行，只按文本 diff 会只重画其中一行，导致图片被截断/残留。
fn expand_range_for_images(
    first_changed: usize,
    last_changed: usize,
    previous: &[String],
    new_lines: &[String],
) -> (usize, usize) {
    let mut first = first_changed;
    let mut last = last_changed;
    for lines in [previous, new_lines] {
        for (index, line) in lines.iter().enumerate() {
            if crate::image::extract_kitty_image_ids(line).is_empty() {
                continue;
            }
            let block_end = index + kitty_reserved_rows(lines, index).saturating_sub(1) as usize;
            if index >= first_changed || (index <= last_changed && block_end >= first_changed) {
                first = first.min(index);
                last = last.max(block_end);
            }
        }
    }
    (first, last)
}

/// 上一帧这段行里出现过的图片 id（ref `deleteChangedKittyImages`，`:233-244`）。
fn image_ids_in_range(lines: &[String], first: usize, last: usize) -> Vec<u32> {
    if last < first {
        return Vec::new();
    }
    let mut ids: Vec<u32> = Vec::new();
    for index in first..=last.min(lines.len().saturating_sub(1)) {
        for id in crate::image::extract_kitty_image_ids(lines.get(index).map_or("", String::as_str))
        {
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
    }
    ids
}

/// 整帧里的图片 id（用于更新 `previous_image_ids`）。
fn all_image_ids(lines: &[String]) -> Vec<u32> {
    image_ids_in_range(lines, 0, lines.len().saturating_sub(1))
}

/// 整屏重绘的参数（参数个数已到 clippy 上限，成组传递）。
struct FullRender<'a> {
    width: usize,
    clear: bool,
    height: usize,
    /// 清屏前要删除的 Kitty 图片序列（非清屏时忽略）。
    deletions: &'a str,
}

fn full_render_styled(
    out: &mut String,
    lines: &[String],
    styles: &[Option<crate::style::LineStyle>],
    spans: &[Vec<crate::style::Span>],
    options: FullRender<'_>,
) {
    let FullRender {
        width,
        clear,
        height,
        deletions,
    } = options;
    // 整屏重绘必须**把全部行重写一遍**以重建回滚（ref `tui-main-screen.ts:285-300`）：
    // 只写视口会让清屏后的历史彻底消失（真机反馈"上翻不了历史，完全没法用"）。
    // 超大缓冲下这一帧的开销（35 万行 ≈ 38 MB）只能靠"减少缓冲行数"解决，不能靠截断输出。
    let _ = height;
    out.push_str(SYNC_START);
    if clear {
        // 先删掉上一帧上传的图片：清屏不会释放终端侧的图片数据（ref `:283-289`）。
        out.push_str(deletions);
        out.push_str(CLEAR_ALL);
    }
    for (i, line) in lines.iter().enumerate() {
        if i > 0 {
            out.push_str("\r\n");
        }
        let line_spans = spans.get(i).map(Vec::as_slice).unwrap_or(&[]);
        if !line_spans.is_empty() {
            write_spans(out, line, line_spans, width.max(visible_width(line)));
            continue;
        }
        match styles.get(i).and_then(|slot| slot.as_ref()) {
            Some(style) => {
                // 与增量路径同口径：前导空格不染色；背景色块整行覆盖、
                // 且**补位空格要写在行内复位之前**（ref `utils.ts:1050-1058`）。
                let (visible, trailing): (&str, &str) = if style.bg.is_some() {
                    split_trailing_controls(line)
                } else {
                    (line.as_str(), "")
                };
                let lead = visible.len() - visible.trim_start().len();
                // 前导空格**永远只带底色**：有前景色时也不给它们上色
                // （T75 真彩逐格实测：bash 输出行首那个空格 TS 是 fg=null + 底色）。
                if lead > 0 {
                    if style.bg.is_some() {
                        let pad = padding_style(*style);
                        out.push_str(&pad.prefix());
                        out.push_str(&visible[..lead]);
                        out.push_str(&pad.reset());
                    } else {
                        out.push_str(&visible[..lead]);
                    }
                }
                out.push_str(&style.prefix());
                out.push_str(&visible[lead..]);
                if style.bg.is_some() {
                    let used = visible_width(visible);
                    if used < width {
                        let pad = padding_style(*style);
                        out.push_str("\u{1b}[0m");
                        out.push_str(&pad.prefix());
                        out.push_str(&" ".repeat(width - used));
                        out.push_str(&pad.reset());
                    }
                }
                out.push_str(&style.reset());
                out.push_str(trailing);
            }
            None => out.push_str(line),
        }
    }
    out.push_str(SYNC_END);
}

/// 从渲染行中提取光标位置并从行内剥除标记（`tui.ts:1382-1400` `extractCursorPosition`）。
///
/// 只扫描**末 `height` 行**（可见视口）；`row` 为行下标、`col` 为该行标记之前的可见宽度。
/// 返回 `(位置, 行数组是否被改动)`。
#[must_use]
pub fn extract_cursor_position(lines: &mut [String], height: usize) -> Option<(usize, usize)> {
    extract_cursor_position_with_index(lines, height).map(|(row, col, _index)| (row, col))
}

/// 同 [`extract_cursor_position`]，额外返回被剥掉的标记在该行内的**字节下标**。
///
/// 用途：span 的偏移是在**带标记**的行上算出来的（`header_spans` 在 `marker_apply` 之后跑），
/// 剥掉 7 字节标记后必须把标记之后的 span 偏移整体左移，否则切片会落进行尾的
/// `SEGMENT_RESET` 里 —— 真机 `;;` / `0m` 残留就是这个（2026-10-31 由 `PI_TUI_OUTPUT_DUMP`
/// 取证：`…\e]8` + `\e[0m` + `;;\a`，即 OSC 8 被 span 边界切成两半）。
#[must_use]
pub fn extract_cursor_position_with_index(
    lines: &mut [String],
    height: usize,
) -> Option<(usize, usize, usize)> {
    let start = lines.len().saturating_sub(height);
    for (row, line) in lines.iter_mut().enumerate().skip(start) {
        if let Some(index) = line.find(CURSOR_MARKER) {
            let prefix = &line[..index];
            let col = visible_width(prefix);
            let mut stripped = String::with_capacity(line.len());
            stripped.push_str(prefix);
            stripped.push_str(&line[index + CURSOR_MARKER.len()..]);
            *line = stripped;
            return Some((row, col, index));
        }
    }
    None
}

/// 把"带标记行"上的字节偏移换算到"已剥标记行"上（标记之后的偏移左移标记长度）。
fn shift_past_marker(offset: usize, marker_index: usize) -> usize {
    let marker_len = CURSOR_MARKER.len();
    if offset > marker_index + marker_len {
        offset - marker_len
    } else if offset > marker_index {
        // 落在标记自身范围内的偏移：收敛到标记起点（等价于"该字符已被标记占据"）。
        marker_index
    } else {
        offset
    }
}

/// 生成光标定位字节（`tui-main-screen.ts:623-660` `positionHardwareCursor`）。
///
/// - 无光标或 `total_lines == 0` ⇒ 只隐藏光标；
/// - 否则把行夹到 `[0, total_lines-1]`、列夹到 `>= 0`，写行位移（`\e[nA/B`）+ 绝对列（`\e[{col+1}G`），
///   再按 `show_hardware_cursor` 写 `\e[?25h` / `\e[?25l`。
///   同时返回更新后的 `hardware_cursor_row`。
fn position_hardware_cursor(
    state: &mut DiffState,
    cursor_pos: Option<(usize, usize)>,
    total_lines: usize,
) -> String {
    let mut out = String::new();
    let Some((row, col)) = cursor_pos else {
        out.push_str(HIDE_CURSOR);
        return out;
    };
    if total_lines == 0 {
        out.push_str(HIDE_CURSOR);
        return out;
    }
    let target_row = row.min(total_lines - 1);
    let target_col = col;
    state.cursor_col = target_col;
    let row_delta = target_row as i64 - state.hardware_cursor_row as i64;
    push_move(&mut out, row_delta);
    out.push_str(&format!("\x1b[{}G", target_col + 1));
    state.hardware_cursor_row = target_row;
    out.push_str(if state.show_hardware_cursor {
        SHOW_CURSOR
    } else {
        HIDE_CURSOR
    });
    out
}

/// 主屏差分渲染（`TuiMainScreen.doRender` 的纯函数版本，`tui-main-screen.ts:247-618`）。
///
/// 输入：状态、合成好的行数组（未加行尾复位）、终端宽高；输出：要写往终端的字节串（UTF-8 字符串）。
/// 不做 I/O、不写日志、不处理 kitty 图片与覆盖层（上游在这些分支上另有副作用，本移植未含，见文档）。
///
/// # Errors
/// 任一行可见宽度 > `width` 时返回 [`DiffRenderError::LineTooWide`]（对应上游抛错路径）。
/// 单次写出的**字节**上限（ref `tui-main-screen.ts:9` `MAX_RENDER_WRITE_CHARS = 1024 * 1024`）。
pub const MAX_RENDER_WRITE_CHARS: usize = 1024 * 1024;

/// 把一帧的完整字节按 ref `BoundedTerminalWriter.append()`（`tui-main-screen.ts:31-58`）
/// 的规则切成若干块，供调用方**逐块写出**。
///
/// 为什么必须切块（F49/Y1）：首帧要写出整段历史（ref 同样如此，见 `:277-300`）。若把
/// 十几 MB 拼成一个 `String` 再一次 `write_all`，终端在整个拼接期间收不到任何字节
/// （体感"从头刷一遍、几分钟不出画面"），内存峰值也等于整屏。ref 的做法是缓冲满 1 MiB
/// 就 `flush()`，边算边写。
///
/// 切点**绝不落在转义序列中间**：只在 `\x1b` 之前切（CSI/OSC 都以 `\x1b` 起头），
/// 并避免切开 UTF-8 多字节序列（按 `char_indices` 走）。
#[must_use]
pub fn split_writes(frame: &str, limit: usize) -> Vec<&str> {
    if limit == 0 || frame.len() <= limit {
        return vec![frame];
    }
    let mut out: Vec<&str> = Vec::new();
    let mut start = 0usize;
    // 本块内最近一次"可以安全切"的偏移：换行之后，或一个 `\x1b` 之前。
    // 关键（F49/Y1）：**不能把"块内出现过换行"当作切块前提** —— 单行超过上限时旧实现会
    // 一路退化成一次超大 `write_all`（真实 95 MB 会话首帧单次写 50 MB、耗时 59 秒）。
    // 这里没有安全点时也照切，只保证不切断 UTF-8 序列（`char_indices` 给的边界必然安全）。
    let mut safe: Option<usize> = None;
    for (index, ch) in frame.char_indices() {
        if ch == '\x1b' && index > start {
            safe = Some(index);
        }
        if ch == '\n' {
            safe = Some(index + 1);
        }
        if index - start >= limit {
            // 优先切在安全点，但安全点**不得超过上限**（否则块会超出 `limit`）；
            // 没有合适的安全点时切在当前位置（不切断 UTF-8，`char_indices` 给的边界必安全）。
            let cut = match safe {
                Some(value) if value > start && value - start <= limit => value,
                Some(_) | None => {
                    // `start + limit` 可能落在多字节字符中间 ⇒ 回退到最近的字符边界。
                    let mut candidate = (start + limit).min(frame.len());
                    while candidate > start && !frame.is_char_boundary(candidate) {
                        candidate -= 1;
                    }
                    if candidate > start {
                        candidate
                    } else {
                        index
                    }
                }
            };
            if cut > start {
                out.push(&frame[start..cut]);
                start = cut;
                safe = None;
            }
        }
    }
    if start < frame.len() {
        out.push(&frame[start..]);
    }
    out
}

pub fn diff_render(
    state: &mut DiffState,
    lines: &[String],
    width: usize,
    height: usize,
) -> Result<String, DiffRenderError> {
    // v1 夹具的假终端**忽略** `hideCursor/showCursor` ⇒ v1 的期望字节里不含光标序列；
    // 因此默认入口只返回渲染字节（行为与扩展前逐字节相同），光标字节由
    // [`diff_render_with_cursor`] 单独给出（W2 光标夹具用它比对）。
    let (out, _cursor) = diff_render_with_cursor(state, lines, width, height)?;
    Ok(out)
}

/// 同 [`diff_render`]，但额外返回**光标定位字节**（`positionHardwareCursor` 的输出，`tui-main-screen.ts:623-660`）。
///
/// 顺序与上游一致：先 `extractCursorPosition`（`:270`）→ 渲染 → `positionHardwareCursor`（`:614`、`:448` 等）。
/// 调用方应按 `render_bytes + cursor_bytes` 的顺序写往终端。
///
/// # Errors
/// 同 [`diff_render`]。
/// 带**整行样式**的差分渲染（P8d/C4）：文本与增量逻辑完全复用，
/// 只在"写这一行"时在行首加 SGR、行尾复位。宽度仍按纯文本计算。
pub fn diff_render_with_cursor_styled(
    state: &mut DiffState,
    lines: &[String],
    styles: &[Option<crate::style::LineStyle>],
    spans: &[Vec<crate::style::Span>],
    width: usize,
    height: usize,
) -> Result<(String, String), DiffRenderError> {
    let mut owned: Vec<String> = lines.to_vec();
    let found = extract_cursor_position_with_index(&mut owned, height);
    let cursor_pos = found.map(|(row, col, _index)| (row, col));
    // 标记（7 字节）已从该行剥掉，而 span 偏移是按"带标记"的行算的 ⇒ 把标记之后的
    // 偏移整体减 7，否则行尾 `SEGMENT_RESET` 会被 span 边界切开（`;;` / `0m` 残留）。
    let shifted_spans: Option<Vec<Vec<crate::style::Span>>> = found.and_then(|(row, _, index)| {
        let mut copy = spans.to_vec();
        let row_spans = copy.get_mut(row)?;
        for span in row_spans.iter_mut() {
            span.start = shift_past_marker(span.start, index);
            span.end = shift_past_marker(span.end, index);
        }
        Some(copy)
    });
    let spans = shifted_spans.as_deref().unwrap_or(spans);
    let out = diff_render_body_styled(state, &owned, styles, spans, width, height)?;
    dump_debug_frame(state, &owned, width, height);
    let cursor_bytes = position_hardware_cursor(state, cursor_pos, owned.len());
    Ok((out, cursor_bytes))
}

pub fn diff_render_with_cursor(
    state: &mut DiffState,
    lines: &[String],
    width: usize,
    height: usize,
) -> Result<(String, String), DiffRenderError> {
    let mut owned: Vec<String> = lines.to_vec();
    let cursor_pos = extract_cursor_position(&mut owned, height);
    let out = diff_render_body(state, &owned, width, height)?;
    dump_debug_frame(state, &owned, width, height);
    let cursor_bytes = position_hardware_cursor(state, cursor_pos, owned.len());
    Ok((out, cursor_bytes))
}

/// 与 ref `tui-main-screen.ts:569-598` 同款的调试转储（`PI_TUI_DEBUG=1` 才写）。
///
/// ref 写到 `/tmp/tui/render-<ts>-<rand>.log`，字段含 `viewportTop` / `newLines.length`
/// 与 `=== newLines ===` 的完整缓冲；这里只对齐**定位视口问题需要的**那几个字段，
/// 同样是"环境变量没开就完全不做事"。
fn dump_debug_frame(state: &DiffState, lines: &[String], width: usize, height: usize) {
    if std::env::var("PI_TUI_DEBUG").ok().as_deref() != Some("1") {
        return;
    }
    let directory = std::path::Path::new("/tmp/tui");
    if std::fs::create_dir_all(directory).is_err() {
        return;
    }
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0);
    let path = directory.join(format!("pi-rs-render-{stamp}.log"));
    let Ok(mut file) = std::fs::File::create(&path) else {
        return;
    };
    use std::io::Write as _;
    let _ = writeln!(file, "viewportTop: {}", state.previous_viewport_top);
    let _ = writeln!(file, "cursorRow: {}", state.cursor_row);
    let _ = writeln!(file, "width: {width}");
    let _ = writeln!(file, "height: {height}");
    let _ = writeln!(file, "newLines.length: {}", lines.len());
    let _ = writeln!(file, "previousLines.length: {}", state.previous_lines.len());
    let _ = writeln!(file, "maxLinesRendered: {}", state.max_lines_rendered);
    let _ = writeln!(file, "=== newLines ===");
    for (index, line) in lines.iter().enumerate() {
        let _ = writeln!(file, "{index}\t{line}");
    }
}

/// 写出一行（含 `2K` + 行样式/行内 spans），并检查宽度上限。
fn write_diff_line(
    out: &mut String,
    index: usize,
    line: &str,
    style: Option<&crate::style::LineStyle>,
    line_spans: &[crate::style::Span],
    width: usize,
) -> Result<(), DiffRenderError> {
    let width_of_line = visible_width(line);
    if width_of_line > width {
        return Err(DiffRenderError::LineTooWide {
            index,
            width,
            line_width: width_of_line,
        });
    }
    out.push_str("\x1b[2K");
    if line_spans.is_empty() {
        match style {
            Some(style) => {
                let (visible, trailing): (&str, &str) = if style.bg.is_some() {
                    split_trailing_controls(line)
                } else {
                    (line, "")
                };
                let lead = visible.len() - visible.trim_start().len();
                if lead > 0 {
                    if style.bg.is_some() {
                        let box_pad = usize::from(visible.starts_with(' ')).min(lead);
                        let pad = padding_style(*style);
                        if box_pad > 0 {
                            out.push_str(&pad.prefix());
                            out.push_str(&visible[..box_pad]);
                            out.push_str(&pad.reset());
                        }
                        if lead > box_pad {
                            out.push_str(&style.prefix());
                            out.push_str(&visible[box_pad..lead]);
                            out.push_str(&style.reset());
                        }
                    } else if lead >= 2 && !visible.trim_start().starts_with("Type to search") {
                        out.push_str(&style.prefix());
                        out.push_str(&visible[..lead]);
                        out.push_str(&style.reset());
                    } else {
                        out.push_str(&visible[..lead]);
                    }
                }
                out.push_str(&style.prefix());
                out.push_str(&visible[lead..]);
                if style.bg.is_some() {
                    let used = visible_width(visible);
                    if used < width {
                        let pad = padding_style(*style);
                        out.push_str("\u{1b}[0m");
                        out.push_str(&pad.prefix());
                        out.push_str(&" ".repeat(width - used));
                        out.push_str(&pad.reset());
                    }
                }
                out.push_str(&style.reset());
                out.push_str(trailing);
            }
            None => out.push_str(line),
        }
    } else {
        write_spans(out, line, line_spans, width);
    }
    Ok(())
}

fn diff_render_body(
    state: &mut DiffState,
    lines: &[String],
    width: usize,
    height: usize,
) -> Result<String, DiffRenderError> {
    diff_render_body_styled(state, lines, &[], &[], width, height)
}

/// `PI_TUI_DEBUG_REDRAW=1` 时把"整屏重绘的原因"追加到 `/tmp/pi-tui-debug.log`
/// （ref `tui-main-screen.ts:320-327` 的 `logRedraw`；排查"全屏刷新/卡顿"只看这一行就够）。
fn log_redraw(reason: &str, previous: usize, new: usize, height: usize) {
    if std::env::var_os("PI_TUI_DEBUG_REDRAW").is_none() {
        return;
    }
    use std::io::Write as _;
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open("/tmp/pi-tui-debug.log")
    {
        let _ = writeln!(
            file,
            "fullRender: {reason} (prev={previous}, new={new}, height={height})"
        );
    }
}

fn diff_render_body_styled(
    state: &mut DiffState,
    lines: &[String],
    styles: &[Option<crate::style::LineStyle>],
    spans: &[Vec<crate::style::Span>],
    width: usize,
    height: usize,
) -> Result<String, DiffRenderError> {
    let mut out = String::new();
    let width_changed = state.previous_width != 0 && state.previous_width != width;
    let height_changed = state.previous_height != 0 && state.previous_height != height;
    let previous_buffer_length = if state.previous_height > 0 {
        state.previous_viewport_top + state.previous_height
    } else {
        height
    };
    let mut prev_viewport_top = if height_changed {
        previous_buffer_length.saturating_sub(height)
    } else {
        state.previous_viewport_top
    };
    let mut viewport_top = prev_viewport_top;
    let mut hardware_cursor_row = state.hardware_cursor_row;

    // applyLineResets（`tui.ts:1353-1358`）：每行归一化后接 SEGMENT_RESET。
    let mut new_lines: Vec<String> = Vec::with_capacity(lines.len());
    for line in lines {
        let mut normalized = String::with_capacity(line.len() + SEGMENT_RESET.len());
        normalize_terminal_output_into(&mut normalized, line);
        normalized.push_str(SEGMENT_RESET);
        new_lines.push(normalized);
    }
    // 清屏/整屏重绘前要删除的图片 id：上一帧全部（ref `previousKittyImageIds`）。
    let deletions = crate::image::delete_kitty_images(&state.previous_image_ids);

    // 首次渲染：不清屏，直接整屏输出（`:345-350`）。
    // 挂起恢复等场景：屏幕可能已被别的内容覆盖，必须清屏后整屏重绘，
    // 不能走"首帧假定屏幕干净"的分支（`tui-main-screen.ts:337-341`）。
    if state.force_clear {
        log_redraw(
            "force_clear",
            state.previous_lines.len(),
            new_lines.len(),
            height,
        );
        state.force_clear = false;
        full_render_styled(
            &mut out,
            &new_lines,
            styles,
            spans,
            FullRender {
                width,
                clear: true,
                height,
                deletions: &deletions,
            },
        );
        state.full_redraw_count += 1;
        state.cursor_row = new_lines.len().saturating_sub(1);
        state.hardware_cursor_row = state.cursor_row;
        state.max_lines_rendered = new_lines.len();
        state.previous_viewport_top = new_lines.len().max(height).saturating_sub(height);
        state.previous_image_ids = all_image_ids(&new_lines);
        state.previous_lines = new_lines;
        state.previous_styles = styles.to_vec();
        state.previous_spans = spans.to_vec();
        state.previous_width = width;
        state.previous_height = height;
        return Ok(out);
    }

    if state.previous_lines.is_empty() && !width_changed && !height_changed {
        log_redraw("first render", 0, new_lines.len(), height);
        full_render_styled(
            &mut out,
            &new_lines,
            styles,
            spans,
            FullRender {
                width,
                clear: false,
                height,
                deletions: "",
            },
        );
        state.full_redraw_count += 1;
        state.cursor_row = new_lines.len().saturating_sub(1);
        state.hardware_cursor_row = state.cursor_row;
        state.max_lines_rendered = new_lines.len();
        state.previous_viewport_top = new_lines.len().max(height).saturating_sub(height);
        state.previous_image_ids = all_image_ids(&new_lines);
        state.previous_lines = new_lines;
        state.previous_styles = styles.to_vec();
        state.previous_spans = spans.to_vec();
        state.previous_width = width;
        state.previous_height = height;
        return Ok(out);
    }

    // 宽度变化必然整屏重绘（换行位置变化，`:357-361`）。
    // 高度变化（非 Termux）同样整屏重绘（`:366-371`；Termux 判断在纯函数中不参与，见文档）。
    // clearOnShrink：内容比历史最大行数短且无覆盖层时整屏重绘（`:375-379`）。
    if width_changed || height_changed {
        log_redraw(
            if width_changed {
                "width changed"
            } else {
                "height changed"
            },
            state.previous_lines.len(),
            new_lines.len(),
            height,
        );
        full_render_styled(
            &mut out,
            &new_lines,
            styles,
            spans,
            FullRender {
                width,
                clear: true,
                height,
                deletions: &deletions,
            },
        );
        state.full_redraw_count += 1;
        state.cursor_row = new_lines.len().saturating_sub(1);
        state.hardware_cursor_row = state.cursor_row;
        state.max_lines_rendered = new_lines.len();
        state.previous_viewport_top = new_lines.len().max(height).saturating_sub(height);
        state.previous_image_ids = all_image_ids(&new_lines);
        state.previous_lines = new_lines;
        state.previous_styles = styles.to_vec();
        state.previous_spans = spans.to_vec();
        state.previous_width = width;
        state.previous_height = height;
        return Ok(out);
    }

    // ref `tui-main-screen.ts:369-373`：`getClearOnShrink() && newLines.length < maxLinesRendered
    // && !hasOverlayEntries`。浮层（我们的 panel）存在时**不**走整屏重绘——否则会多清一次屏，
    // 把 `previous_viewport_top` 归 0 而后续帧的落点随之整体偏移。
    let has_overlay = state.has_overlay;
    let clear_shrink =
        state.clear_on_shrink && new_lines.len() < state.max_lines_rendered && !has_overlay;
    if clear_shrink {
        log_redraw(
            "clearOnShrink",
            state.previous_lines.len(),
            new_lines.len(),
            height,
        );
        full_render_styled(
            &mut out,
            &new_lines,
            styles,
            spans,
            FullRender {
                width,
                clear: true,
                height,
                deletions: &deletions,
            },
        );
        state.full_redraw_count += 1;
        state.cursor_row = new_lines.len().saturating_sub(1);
        state.hardware_cursor_row = state.cursor_row;
        state.max_lines_rendered = new_lines.len();
        state.previous_viewport_top = new_lines.len().max(height).saturating_sub(height);
        state.previous_image_ids = all_image_ids(&new_lines);
        state.previous_lines = new_lines;
        state.previous_styles = styles.to_vec();
        state.previous_spans = spans.to_vec();
        state.previous_width = width;
        state.previous_height = height;
        return Ok(out);
    }
    let pin_shrink = state.pin_bottom_on_shrink
        && height > 0
        && new_lines.len() < state.previous_lines.len()
        && new_lines.len() >= height
        && !has_overlay;
    if pin_shrink {
        let pin_top = new_lines.len().saturating_sub(height);
        let viewport_has_images =
            !image_ids_in_range(&new_lines, pin_top, pin_top + height.saturating_sub(1)).is_empty()
                || !image_ids_in_range(
                    &state.previous_lines,
                    prev_viewport_top,
                    prev_viewport_top + height.saturating_sub(1),
                )
                .is_empty();
        if viewport_has_images {
            log_redraw(
                &format!(
                    "pinBottomOnShrink with kitty images (previous={}, new={})",
                    state.previous_lines.len(),
                    new_lines.len()
                ),
                state.previous_lines.len(),
                new_lines.len(),
                height,
            );
            full_render_styled(
                &mut out,
                &new_lines,
                styles,
                spans,
                FullRender {
                    width,
                    clear: true,
                    height,
                    deletions: &deletions,
                },
            );
            state.full_redraw_count += 1;
            state.cursor_row = new_lines.len().saturating_sub(1);
            state.hardware_cursor_row = state.cursor_row;
            state.max_lines_rendered = new_lines.len();
            state.previous_viewport_top = new_lines.len().max(height).saturating_sub(height);
            state.previous_image_ids = all_image_ids(&new_lines);
            state.previous_lines = new_lines;
            state.previous_styles = styles.to_vec();
            state.previous_spans = spans.to_vec();
            state.previous_width = width;
            state.previous_height = height;
            return Ok(out);
        }
        out.push_str(SYNC_START);
        let current_screen_row = hardware_cursor_row
            .saturating_sub(prev_viewport_top)
            .min(height.saturating_sub(1));
        if current_screen_row > 0 {
            out.push_str(&format!("\x1b[{current_screen_row}A"));
        }
        out.push('\r');
        for row in 0..height {
            if row > 0 {
                out.push_str("\r\n");
            }
            let index = pin_top + row;
            let line = new_lines.get(index).map_or("", String::as_str);
            write_diff_line(
                &mut out,
                index,
                line,
                styles.get(index).and_then(|slot| slot.as_ref()),
                spans.get(index).map(Vec::as_slice).unwrap_or(&[]),
                width,
            )?;
        }
        out.push_str(SYNC_END);
        state.cursor_row = new_lines.len().saturating_sub(1);
        state.hardware_cursor_row = state.cursor_row;
        state.max_lines_rendered = state.max_lines_rendered.max(new_lines.len());
        state.previous_viewport_top = pin_top;
        state.previous_image_ids = all_image_ids(&new_lines);
        state.previous_lines = new_lines;
        state.previous_styles = styles.to_vec();
        state.previous_spans = spans.to_vec();
        state.previous_width = width;
        state.previous_height = height;
        return Ok(out);
    }

    // 找出首/末变化行（`:382-400`）。
    let mut first_changed: Option<usize> = None;
    let mut last_changed: usize = 0;
    let max_lines = new_lines.len().max(state.previous_lines.len());
    for i in 0..max_lines {
        let old_line = state.previous_lines.get(i).map_or("", String::as_str);
        let new_line = new_lines.get(i).map_or("", String::as_str);
        let old_style = state.previous_styles.get(i).copied().flatten();
        let new_style = styles.get(i).copied().flatten();
        // `None`（该行没有 span）与 `Some(空 vec)`（占位）语义相同，必须视为相等，
        // 否则 `previous_spans` 与 `spans` 长度不一致时，边界行会被永久判成"变化"，
        // 于是每帧都从那一行重画到屏幕底部（错误状态输出量随历史平方增长）。
        let old_spans = state
            .previous_spans
            .get(i)
            .filter(|line_spans| !line_spans.is_empty());
        let new_spans = spans.get(i).filter(|line_spans| !line_spans.is_empty());
        if old_line != new_line || old_style != new_style || old_spans != new_spans {
            if first_changed.is_none() {
                first_changed = Some(i);
            }
            last_changed = i;
        }
    }
    let appended_lines = new_lines.len() > state.previous_lines.len();
    if appended_lines {
        if first_changed.is_none() {
            first_changed = Some(state.previous_lines.len());
        }
        last_changed = new_lines.len().saturating_sub(1);
    }

    // 没有变化：只更新高度（`:411-417`）。
    let Some(first_changed) = first_changed else {
        state.previous_viewport_top = prev_viewport_top;
        state.previous_height = height;
        return Ok(out);
    };
    // 图片块的行数靠"其后空行"体现，只按文本 diff 会漏画/截断；
    // 把区间扩到整块（ref `expandChangedRangeForKittyImages`，`:207-231`）。
    let (first_changed, last_changed) = expand_range_for_images(
        first_changed,
        last_changed,
        &state.previous_lines,
        &new_lines,
    );
    let append_start =
        appended_lines && first_changed == state.previous_lines.len() && first_changed > 0;
    // 这段行里上一帧画过的图片要先删除（重画文本不会擦掉终端侧的图片像素）。
    let range_deletions = crate::image::delete_kitty_images(&image_ids_in_range(
        &state.previous_lines,
        first_changed,
        last_changed,
    ));

    // 变化全落在"被删除的行"上：只清行不重画（`:420-455`）。
    if first_changed >= new_lines.len() {
        if state.previous_lines.len() > new_lines.len() {
            out.push_str(SYNC_START);
            let target_row = new_lines.len().saturating_sub(1);
            if target_row < prev_viewport_top {
                out.clear();
                full_render_styled(
                    &mut out,
                    &new_lines,
                    styles,
                    spans,
                    FullRender {
                        width,
                        clear: true,
                        height,
                        deletions: &deletions,
                    },
                );
                state.full_redraw_count += 1;
                state.cursor_row = new_lines.len().saturating_sub(1);
                state.hardware_cursor_row = state.cursor_row;
                state.max_lines_rendered = new_lines.len();
                state.previous_viewport_top = new_lines.len().max(height).saturating_sub(height);
                state.previous_image_ids = all_image_ids(&new_lines);
                state.previous_lines = new_lines;
                state.previous_styles = styles.to_vec();
                state.previous_spans = spans.to_vec();
                state.previous_width = width;
                state.previous_height = height;
                return Ok(out);
            }
            let line_diff = compute_line_diff(
                target_row as i64,
                hardware_cursor_row as i64,
                prev_viewport_top as i64,
                viewport_top as i64,
            );
            push_move(&mut out, line_diff);
            out.push('\r');
            let extra_lines = state.previous_lines.len() - new_lines.len();
            if extra_lines > height {
                log_redraw(
                    "extraLines > height",
                    state.previous_lines.len(),
                    new_lines.len(),
                    height,
                );
                out.clear();
                full_render_styled(
                    &mut out,
                    &new_lines,
                    styles,
                    spans,
                    FullRender {
                        width,
                        clear: true,
                        height,
                        deletions: &deletions,
                    },
                );
                state.full_redraw_count += 1;
                state.cursor_row = new_lines.len().saturating_sub(1);
                state.hardware_cursor_row = state.cursor_row;
                state.max_lines_rendered = new_lines.len();
                state.previous_viewport_top = new_lines.len().max(height).saturating_sub(height);
                state.previous_image_ids = all_image_ids(&new_lines);
                state.previous_lines = new_lines;
                state.previous_styles = styles.to_vec();
                state.previous_spans = spans.to_vec();
                state.previous_width = width;
                state.previous_height = height;
                return Ok(out);
            }
            let clear_start_offset = if new_lines.is_empty() { 0 } else { 1 };
            if extra_lines > 0 && clear_start_offset > 0 {
                out.push_str(&format!("\x1b[{clear_start_offset}B"));
            }
            for i in 0..extra_lines {
                out.push_str("\r\x1b[2K");
                if i + 1 < extra_lines {
                    out.push_str("\x1b[1B");
                }
            }
            let move_back = (extra_lines + clear_start_offset).saturating_sub(1);
            if move_back > 0 {
                out.push_str(&format!("\x1b[{move_back}A"));
            }
            out.push_str(SYNC_END);
            state.cursor_row = target_row;
            state.hardware_cursor_row = target_row;
        }
        commit_written_styles(state, styles, first_changed, first_changed);
        state.previous_image_ids = all_image_ids(&new_lines);
        state.previous_lines = new_lines;
        state.previous_viewport_top = prev_viewport_top;
        state.previous_width = width;
        state.previous_height = height;
        return Ok(out);
    }

    // 首个变化行在**上一帧视口之上**：差分无法触达，整屏重绘（`:457-463`）。
    if first_changed < prev_viewport_top {
        log_redraw(
            "firstChanged above viewport",
            state.previous_lines.len(),
            new_lines.len(),
            height,
        );
        // 排障：把"视口之上"实际变化的行打出来（只在前 3 行差异，避免日志爆炸）。
        // 例：`/resume` 只多出完成框 2 行，但若判到 35 万行之前，说明中间有行被连带改变。
        if std::env::var_os("PI_TUI_DEBUG_REDRAW").is_some() {
            use std::io::Write as _;
            if let Ok(mut file) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open("/tmp/pi-tui-debug.log")
            {
                let mut shown = 0;
                for i in 0..max_lines {
                    if shown >= 3 {
                        break;
                    }
                    let old_line = state.previous_lines.get(i).map_or("", String::as_str);
                    let new_line = new_lines.get(i).map_or("", String::as_str);
                    let old_style = state.previous_styles.get(i).copied().flatten();
                    let new_style = styles.get(i).copied().flatten();
                    let old_spans = state
                        .previous_spans
                        .get(i)
                        .filter(|line_spans| !line_spans.is_empty());
                    let new_spans = spans.get(i).filter(|line_spans| !line_spans.is_empty());
                    if old_line != new_line || old_style != new_style || old_spans != new_spans {
                        let _ = writeln!(
                            file,
                            "  diff[{i}] line={} style={} spans={}\n    old={:?}\n    new={:?}",
                            old_line != new_line,
                            old_style != new_style,
                            old_spans != new_spans,
                            old_line.chars().take(60).collect::<String>(),
                            new_line.chars().take(60).collect::<String>()
                        );
                        let _ = writeln!(file, "    old_spans={:?}", old_spans);
                        let _ = writeln!(file, "    new_spans={:?}", new_spans);
                        shown += 1;
                    }
                }
            }
        }
        full_render_styled(
            &mut out,
            &new_lines,
            styles,
            spans,
            FullRender {
                width,
                clear: true,
                height,
                deletions: &deletions,
            },
        );
        state.full_redraw_count += 1;
        state.cursor_row = new_lines.len().saturating_sub(1);
        state.hardware_cursor_row = state.cursor_row;
        state.max_lines_rendered = new_lines.len();
        state.previous_viewport_top = new_lines.len().max(height).saturating_sub(height);
        state.previous_image_ids = all_image_ids(&new_lines);
        state.previous_lines = new_lines;
        state.previous_styles = styles.to_vec();
        state.previous_spans = spans.to_vec();
        state.previous_width = width;
        state.previous_height = height;
        return Ok(out);
    }

    // 增量渲染（`:465-570`）。
    out.push_str(SYNC_START);
    out.push_str(&range_deletions);
    let prev_viewport_bottom = prev_viewport_top + height - 1;
    let move_target_row = if append_start {
        first_changed - 1
    } else {
        first_changed
    };
    if move_target_row > prev_viewport_bottom {
        let current_screen_row =
            (hardware_cursor_row.saturating_sub(prev_viewport_top)).min(height.saturating_sub(1));
        let move_to_bottom = height.saturating_sub(1).saturating_sub(current_screen_row);
        if move_to_bottom > 0 {
            out.push_str(&format!("\x1b[{move_to_bottom}B"));
        }
        let scroll = move_target_row - prev_viewport_bottom;
        for _ in 0..scroll {
            out.push_str("\r\n");
        }
        prev_viewport_top += scroll;
        viewport_top += scroll;
        hardware_cursor_row = move_target_row;
    }
    let line_diff = compute_line_diff(
        move_target_row as i64,
        hardware_cursor_row as i64,
        prev_viewport_top as i64,
        viewport_top as i64,
    );
    push_move(&mut out, line_diff);
    out.push_str(if append_start { "\r\n" } else { "\r" });

    let render_end = last_changed.min(new_lines.len().saturating_sub(1));
    for (i, line) in new_lines
        .iter()
        .enumerate()
        .take(render_end + 1)
        .skip(first_changed)
    {
        if i > first_changed {
            out.push_str("\r\n");
        }
        write_diff_line(
            &mut out,
            i,
            line,
            styles.get(i).and_then(|slot| slot.as_ref()),
            spans.get(i).map(Vec::as_slice).unwrap_or(&[]),
            width,
        )?;
    }

    let mut final_cursor_row = render_end;
    if state.previous_lines.len() > new_lines.len() {
        if render_end < new_lines.len().saturating_sub(1) {
            let move_down = new_lines.len() - 1 - render_end;
            out.push_str(&format!("\x1b[{move_down}B"));
            final_cursor_row = new_lines.len() - 1;
        }
        let extra_lines = state.previous_lines.len() - new_lines.len();
        for _ in new_lines.len()..state.previous_lines.len() {
            out.push_str("\r\n\x1b[2K");
        }
        out.push_str(&format!("\x1b[{extra_lines}A"));
    }
    out.push_str(SYNC_END);

    state.cursor_row = new_lines.len().saturating_sub(1);
    state.hardware_cursor_row = final_cursor_row;
    state.max_lines_rendered = state.max_lines_rendered.max(new_lines.len());
    state.previous_viewport_top =
        prev_viewport_top.max((final_cursor_row + 1).saturating_sub(height));
    // **只提交实际写出的行**的样式：未写出的行保持"屏幕上的旧样式"，
    // 这样"算出来变了但这一帧没写"的行下一帧还能被检测到并补画
    // （S1 实测：用户消息块的底色就是因为这个而永远没写上屏）。
    commit_written_styles(state, styles, first_changed, render_end);
    state.previous_lines = new_lines;
    state.previous_width = width;
    state.previous_height = height;
    Ok(out)
}

/// 把 `[from, to]` 这段行的样式记为"已写出"，其余行保留旧值。
fn commit_written_styles(
    state: &mut DiffState,
    styles: &[Option<crate::style::LineStyle>],
    from: usize,
    to: usize,
) {
    if let Some(path) = std::env::var_os("PI_TUI_STYLE_DUMP") {
        use std::io::Write as _;
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
        {
            let _ = writeln!(
                file,
                "WRITE from={from} to={to} viewport_top={} lines={}",
                state.previous_viewport_top,
                styles.len()
            );
        }
    }
    state.previous_styles.resize(styles.len(), None);
    if styles.is_empty() || from >= styles.len() {
        return;
    }
    let last = to.min(styles.len() - 1);
    for (index, slot) in state
        .previous_styles
        .iter_mut()
        .enumerate()
        .take(last + 1)
        .skip(from)
    {
        *slot = styles.get(index).copied().flatten();
    }
}

impl std::fmt::Display for DiffRenderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::LineTooWide {
                index,
                width,
                line_width,
            } => write!(
                f,
                "rendered line {index} exceeds terminal width ({line_width} > {width})"
            ),
        }
    }
}

impl std::error::Error for DiffRenderError {}

#[cfg(test)]
mod tests {
    use super::{diff_render, DiffRenderError, DiffState};
    use std::path::PathBuf;

    /// 夹具侧车路径（`tools/difftest/tui-oracle/fixtures.lines.txt`，由 `gen.mjs` 与 JSON 同时生成）。
    fn fixture_path() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../tools/difftest/tui-oracle/fixtures.lines.txt")
    }

    fn decode_base64(input: &str) -> Vec<u8> {
        const TABLE: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = Vec::with_capacity(input.len() / 4 * 3);
        let mut acc: u32 = 0;
        let mut bits = 0;
        for byte in input.bytes() {
            if byte == b'=' {
                break;
            }
            let Some(index) = TABLE.iter().position(|&c| c == byte) else {
                continue;
            };
            acc = (acc << 6) | index as u32;
            bits += 6;
            if bits >= 8 {
                bits -= 8;
                out.push(((acc >> bits) & 0xff) as u8);
            }
        }
        out
    }

    struct Frame {
        width: usize,
        height: usize,
        lines: Vec<String>,
        out: Vec<u8>,
    }

    struct Case {
        id: String,
        frames: Vec<Frame>,
    }

    fn load_cases() -> Vec<Case> {
        let text = std::fs::read_to_string(fixture_path()).expect("读取夹具侧车失败");
        let mut cases: Vec<Case> = Vec::new();
        let mut pending: Option<Frame> = None;
        for line in text.lines() {
            let mut parts = line.split(' ');
            match parts.next() {
                Some("case") => {
                    let id = parts.next().unwrap_or_default().to_string();
                    cases.push(Case {
                        id,
                        frames: Vec::new(),
                    });
                }
                Some("frame") => {
                    let width: usize = parts.next().unwrap_or("0").parse().unwrap_or(0);
                    let height: usize = parts.next().unwrap_or("0").parse().unwrap_or(0);
                    pending = Some(Frame {
                        width,
                        height,
                        lines: Vec::new(),
                        out: Vec::new(),
                    });
                }
                Some("line") => {
                    let data = parts.next().unwrap_or_default();
                    let decoded = decode_base64(data);
                    if let Some(frame) = pending.as_mut() {
                        frame
                            .lines
                            .push(String::from_utf8(decoded).expect("夹具行不是 UTF-8"));
                    }
                }
                Some("out") => {
                    let data = parts.next().unwrap_or_default();
                    if let (Some(frame), Some(case)) = (pending.take(), cases.last_mut()) {
                        let mut frame = frame;
                        frame.out = decode_base64(data);
                        case.frames.push(frame);
                    }
                }
                _ => {}
            }
        }
        cases
    }

    /// 失败时输出用例 id、帧号、首个差异字节偏移与前后各 32 字节。
    #[test]
    fn fixtures_match_ts_oracle_byte_for_byte() {
        let cases = load_cases();
        assert!(cases.len() >= 210, "夹具用例应 ≥210，实际 {}", cases.len());
        let mut failures: Vec<String> = Vec::new();
        for case in &cases {
            let mut state = DiffState::new();
            for (index, frame) in case.frames.iter().enumerate() {
                let actual = match diff_render(&mut state, &frame.lines, frame.width, frame.height)
                {
                    Ok(bytes) => bytes.into_bytes(),
                    Err(error) => {
                        failures.push(format!("{} 帧{index}: 返回错误 {error}", case.id));
                        break;
                    }
                };
                if actual == frame.out {
                    continue;
                }
                let offset = actual
                    .iter()
                    .zip(&frame.out)
                    .position(|(a, b)| a != b)
                    .unwrap_or(actual.len().min(frame.out.len()));
                let from = offset.saturating_sub(32);
                let to_actual = (offset + 32).min(actual.len());
                let to_expected = (offset + 32).min(frame.out.len());
                failures.push(format!(
                    "{} 帧{index}: 首个差异字节 offset={offset}\n  实际[{from}..{to_actual}]={:?}\n  期望[{from}..{to_expected}]={:?}",
                    case.id,
                    String::from_utf8_lossy(&actual[from..to_actual]),
                    String::from_utf8_lossy(&frame.out[from..to_expected]),
                ));
                break;
            }
        }
        assert!(
            failures.is_empty(),
            "夹具未全部通过（{} 个用例失败）：\n{}",
            failures.len(),
            failures.join("\n")
        );
    }

    #[test]
    fn same_state_same_input_is_deterministic() {
        let lines = vec!["a".to_string(), "b".to_string()];
        let mut first = DiffState::new();
        let mut second = DiffState::new();
        let a = diff_render(&mut first, &lines, 20, 10).expect("渲染失败");
        let b = diff_render(&mut second, &lines, 20, 10).expect("渲染失败");
        assert_eq!(a, b);
        let a2 = diff_render(&mut first, &lines, 20, 10).expect("渲染失败");
        let b2 = diff_render(&mut second, &lines, 20, 10).expect("渲染失败");
        assert_eq!(a2, b2);
    }

    #[test]
    fn zero_lines_renders_empty_but_syncs() {
        let mut state = DiffState::new();
        let out = diff_render(&mut state, &[], 10, 5).expect("渲染失败");
        assert_eq!(out, "\x1b[?2026h\x1b[?2026l");
        assert!(state.previous_lines.is_empty());
    }

    /// 满屏历史下内容缩短：默认（上游 clearOnShrink=false）会把 footer 留在旧视口顶行、
    /// 底部清空；`pin_bottom_on_shrink` 打开时整屏重绘并把视口重新钉到底部。
    #[test]
    fn pin_bottom_on_shrink_redraws_when_shrink_leaves_scrollback() {
        let height = 5;
        let width = 20;
        let old: Vec<String> = (0..10).map(|i| format!("line-{i}")).collect();
        let new: Vec<String> = (0..8).map(|i| format!("line-{i}")).collect();

        let mut upstream = DiffState::new();
        let _ = diff_render(&mut upstream, &old, width, height).expect("首帧");
        let out = diff_render(&mut upstream, &new, width, height).expect("缩小");
        assert!(!out.contains("\x1b[2J"), "上游行为不应清屏：{out:?}");
        assert_eq!(
            upstream.previous_viewport_top, 5,
            "上游旧视口停在 10-5=5，新内容末尾仍在屏内上方"
        );

        let mut fixed = DiffState::new();
        fixed.pin_bottom_on_shrink = true;
        let _ = diff_render(&mut fixed, &old, width, height).expect("首帧");
        let redraws_before = fixed.full_redraw_count;
        let out = diff_render(&mut fixed, &new, width, height).expect("缩小");
        assert!(
            !out.contains("\x1b[2J"),
            "pinBottomOnShrink 不得清屏：{out:?}"
        );
        assert!(
            !out.contains("\x1b[3J"),
            "pinBottomOnShrink 不得清 scrollback：{out:?}"
        );
        assert!(out.contains("\x1b[2K"), "应逐行擦除并重画视口：{out:?}");
        assert_eq!(fixed.full_redraw_count, redraws_before, "不得走 fullRender");
        assert_eq!(fixed.previous_viewport_top, 3, "视口应重新贴底（8-5=3）");
        for line in ["line-3", "line-4", "line-5", "line-6", "line-7"] {
            assert!(out.contains(line), "应重画新视口行 {line}: {out:?}");
        }
    }

    #[test]
    fn explicit_clear_on_shrink_keeps_clear_screen_semantics() {
        let mut state = DiffState::new();
        state.clear_on_shrink = true;
        state.pin_bottom_on_shrink = true;
        let old: Vec<String> = (0..10).map(|i| format!("line-{i}")).collect();
        let new: Vec<String> = (0..8).map(|i| format!("line-{i}")).collect();
        let _ = diff_render(&mut state, &old, 20, 5).expect("首帧");
        let out = diff_render(&mut state, &new, 20, 5).expect("缩小");
        assert!(out.contains("\x1b[2J"), "显式 clearOnShrink 仍应清屏");
        assert!(
            out.contains("\x1b[3J"),
            "显式 clearOnShrink 仍应清 scrollback"
        );
    }

    #[test]
    fn pin_bottom_on_shrink_uses_safe_full_redraw_for_kitty_images() {
        let line = "\x1b_Ga=T,f=100,i=42;AAAA\x1b\\".to_string();
        let mut state = DiffState::new();
        state.pin_bottom_on_shrink = true;
        let old: Vec<String> = (0..10)
            .map(|i| {
                if i == 6 {
                    line.clone()
                } else {
                    format!("line-{i}")
                }
            })
            .collect();
        let new: Vec<String> = old[..8].to_vec();
        let _ = diff_render(&mut state, &old, 80, 5).expect("首帧");
        let out = diff_render(&mut state, &new, 80, 5).expect("缩小");
        assert!(
            out.contains("\x1b[2J"),
            "视口含 Kitty 图像时应回退安全整屏路径"
        );
    }

    #[test]
    fn pin_bottom_on_shrink_ignores_shrink_below_screen_height() {
        let mut state = DiffState::new();
        state.pin_bottom_on_shrink = true;
        let old: Vec<String> = (0..3).map(|i| format!("line-{i}")).collect();
        let new: Vec<String> = (0..2).map(|i| format!("line-{i}")).collect();
        let _ = diff_render(&mut state, &old, 20, 5).expect("首帧");
        let out = diff_render(&mut state, &new, 20, 5).expect("缩小");
        assert!(
            !out.contains("\x1b[2J"),
            "不足一屏的缩短不应整屏清屏：{out:?}"
        );
    }

    #[test]
    fn width_one_truncation_is_caller_responsibility() {
        // 上游要求组件自行截断：宽度 1、内容 1 列可渲染；超过 1 列则报错（不 panic）。
        let mut state = DiffState::new();
        let ok = diff_render(&mut state, &["x".to_string()], 1, 3).expect("1 列应可渲染");
        assert!(ok.contains('x'));
        // 上游只在**增量渲染**路径检查宽度（首次整屏渲染不检查）⇒ 第二帧超宽才报错。
        let mut state2 = DiffState::new();
        diff_render(&mut state2, &["x".to_string()], 1, 3).expect("首帧 1 列");
        let error =
            diff_render(&mut state2, &["xy".to_string()], 1, 3).expect_err("超宽应返回错误");
        assert_eq!(
            error,
            DiffRenderError::LineTooWide {
                index: 0,
                width: 1,
                line_width: 2
            }
        );
    }
}

#[cfg(test)]
mod cursor_tests {
    use super::{diff_render_with_cursor, DiffState};
    use std::path::PathBuf;

    fn fixture_path() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../tools/difftest/tui-oracle/fixtures-cursor.lines.txt")
    }

    fn decode_base64(input: &str) -> Vec<u8> {
        const TABLE: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = Vec::new();
        let (mut acc, mut bits) = (0u32, 0u32);
        for byte in input.bytes() {
            let Some(index) = TABLE.iter().position(|&c| c == byte) else {
                continue;
            };
            acc = (acc << 6) | index as u32;
            bits += 6;
            if bits >= 8 {
                bits -= 8;
                out.push(((acc >> bits) & 0xff) as u8);
            }
        }
        out
    }

    struct Frame {
        width: usize,
        height: usize,
        lines: Vec<String>,
        out: Vec<u8>,
    }

    struct Case {
        id: String,
        show_hardware_cursor: bool,
        frames: Vec<Frame>,
    }

    fn load_cases() -> Vec<Case> {
        let text = std::fs::read_to_string(fixture_path()).expect("读取光标夹具侧车失败");
        let mut cases: Vec<Case> = Vec::new();
        let mut pending: Option<Frame> = None;
        for line in text.lines() {
            let mut parts = line.split(' ');
            match parts.next() {
                Some("case") => {
                    let id = parts.next().unwrap_or_default().to_string();
                    let _seed = parts.next();
                    let _frames = parts.next();
                    let show = parts.next() == Some("1");
                    cases.push(Case {
                        id,
                        show_hardware_cursor: show,
                        frames: Vec::new(),
                    });
                }
                Some("frame") => {
                    let width: usize = parts.next().unwrap_or("0").parse().unwrap_or(0);
                    let height: usize = parts.next().unwrap_or("0").parse().unwrap_or(0);
                    pending = Some(Frame {
                        width,
                        height,
                        lines: Vec::new(),
                        out: Vec::new(),
                    });
                }
                Some("line") => {
                    let decoded = decode_base64(parts.next().unwrap_or_default());
                    if let Some(frame) = pending.as_mut() {
                        frame
                            .lines
                            .push(String::from_utf8(decoded).expect("夹具行不是 UTF-8"));
                    }
                }
                Some("out") => {
                    let data = parts.next().unwrap_or_default();
                    if let (Some(mut frame), Some(case)) = (pending.take(), cases.last_mut()) {
                        frame.out = decode_base64(data);
                        case.frames.push(frame);
                    }
                }
                _ => {}
            }
        }
        cases
    }

    /// 光标夹具：`tools/difftest/tui-oracle/fixtures.json`（由 `gen.mjs` 以 ref 真实
    /// `TUI` 渲染生成，含每帧输出的 base64 原文）。
    #[test]
    fn cursor_fixtures_match_ts_oracle_byte_for_byte() {
        let cases = load_cases();
        assert!(cases.len() >= 112, "光标夹具应 ≥112，实际 {}", cases.len());
        let mut failures: Vec<String> = Vec::new();
        for case in &cases {
            let mut state = DiffState::new();
            state.show_hardware_cursor = case.show_hardware_cursor;
            for (index, frame) in case.frames.iter().enumerate() {
                let (render, cursor) = match diff_render_with_cursor(
                    &mut state,
                    &frame.lines,
                    frame.width,
                    frame.height,
                ) {
                    Ok(pair) => pair,
                    Err(error) => {
                        failures.push(format!("{} 帧{index}: 返回错误 {error}", case.id));
                        break;
                    }
                };
                let mut actual = render.into_bytes();
                actual.extend_from_slice(cursor.as_bytes());
                if actual == frame.out {
                    continue;
                }
                let offset = actual
                    .iter()
                    .zip(&frame.out)
                    .position(|(a, b)| a != b)
                    .unwrap_or(actual.len().min(frame.out.len()));
                let from = offset.saturating_sub(32);
                let to_actual = (offset + 32).min(actual.len());
                let to_expected = (offset + 32).min(frame.out.len());
                failures.push(format!(
                    "{} 帧{index}: 首个差异字节 offset={offset}\n  实际[{from}..{to_actual}]={:?}\n  期望[{from}..{to_expected}]={:?}",
                    case.id,
                    String::from_utf8_lossy(&actual[from..to_actual]),
                    String::from_utf8_lossy(&frame.out[from..to_expected]),
                ));
                break;
            }
        }
        assert!(
            failures.is_empty(),
            "光标夹具未全部通过（{} 个失败）：\n{}",
            failures.len(),
            failures.join("\n")
        );
    }
}

/// 退出前把光标移到内容末尾下方并换行（`ref/.../tui-main-screen.ts:168-176` `beforeTerminalStop`）。
///
/// 语义与 ref 逐字一致：无内容 ⇒ 空串；否则 `" "` + `\e[{delta}B|A`（`delta = previous_lines.len() - hardware_cursor_row`）+ `"\r\n"`。
/// `" "` 的作用是**占位**（让空白行上也有字符，确保末行换行时的滚动行为确定）。
#[must_use]
pub fn before_terminal_stop(state: &DiffState) -> String {
    if state.previous_lines.is_empty() {
        return String::new();
    }
    let mut out = String::from(" ");
    let target_row = state.previous_lines.len() as i64;
    let delta = target_row - state.hardware_cursor_row as i64;
    if delta > 0 {
        out.push_str(&format!("\x1b[{delta}B"));
    } else if delta < 0 {
        out.push_str(&format!("\x1b[{}A", -delta));
    }
    out.push_str("\r\n");
    out
}

#[cfg(test)]
mod exit_tests {
    use super::{before_terminal_stop, diff_render_with_cursor, DiffState};
    use std::path::PathBuf;

    fn fixture_path() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../tools/difftest/tui-oracle/fixtures-exit.lines.txt")
    }

    fn decode_base64(input: &str) -> Vec<u8> {
        const TABLE: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = Vec::new();
        let (mut acc, mut bits) = (0u32, 0u32);
        for byte in input.bytes() {
            let Some(index) = TABLE.iter().position(|&c| c == byte) else {
                continue;
            };
            acc = (acc << 6) | index as u32;
            bits += 6;
            if bits >= 8 {
                bits -= 8;
                out.push(((acc >> bits) & 0xff) as u8);
            }
        }
        out
    }

    struct Case {
        id: String,
        show_hardware_cursor: bool,
        frames: Vec<(usize, usize, Vec<String>)>,
        stop: Vec<u8>,
    }

    fn load_cases() -> Vec<Case> {
        let text = std::fs::read_to_string(fixture_path()).expect("读取退出序列夹具失败");
        let mut cases: Vec<Case> = Vec::new();
        let mut pending: Option<(usize, usize, Vec<String>)> = None;
        for line in text.lines() {
            let mut parts = line.split(' ');
            match parts.next() {
                Some("case") => {
                    let id = parts.next().unwrap_or_default().to_string();
                    let _seed = parts.next();
                    let _frames = parts.next();
                    let show = parts.next() == Some("1");
                    let stop = decode_base64(parts.next().unwrap_or_default());
                    cases.push(Case {
                        id,
                        show_hardware_cursor: show,
                        frames: Vec::new(),
                        stop,
                    });
                }
                Some("frame") => {
                    let width: usize = parts.next().unwrap_or("0").parse().unwrap_or(0);
                    let height: usize = parts.next().unwrap_or("0").parse().unwrap_or(0);
                    pending = Some((width, height, Vec::new()));
                }
                Some("line") => {
                    let decoded = decode_base64(parts.next().unwrap_or_default());
                    if let Some((_, _, lines)) = pending.as_mut() {
                        lines.push(String::from_utf8(decoded).expect("夹具行不是 UTF-8"));
                    }
                }
                Some("out") => {
                    let _ = parts.next();
                    if let (Some(frame), Some(case)) = (pending.take(), cases.last_mut()) {
                        case.frames.push(frame);
                    }
                }
                _ => {}
            }
        }
        cases
    }

    /// 读 `fixtures-exit.json` 的侧车，逐用例：跑完帧序列后调用 [`before_terminal_stop`] 并逐字节比对。
    #[test]
    fn exit_fixtures_match_ts_oracle_byte_for_byte() {
        let cases = load_cases();
        assert!(
            cases.len() >= 100,
            "退出序列夹具应 ≥100，实际 {}",
            cases.len()
        );
        let mut failures: Vec<String> = Vec::new();
        for case in &cases {
            let mut state = DiffState::new();
            state.show_hardware_cursor = case.show_hardware_cursor;
            for (width, height, lines) in &case.frames {
                if let Err(error) = diff_render_with_cursor(&mut state, lines, *width, *height) {
                    failures.push(format!("{}: 渲染错误 {error}", case.id));
                    break;
                }
            }
            let actual = before_terminal_stop(&state).into_bytes();
            if actual == case.stop {
                continue;
            }
            let offset = actual
                .iter()
                .zip(&case.stop)
                .position(|(a, b)| a != b)
                .unwrap_or(actual.len().min(case.stop.len()));
            failures.push(format!(
                "{}: 首个差异 offset={offset} 实际={:?} 期望={:?}",
                case.id,
                String::from_utf8_lossy(&actual)
                    .chars()
                    .take(40)
                    .collect::<String>(),
                String::from_utf8_lossy(&case.stop)
                    .chars()
                    .take(40)
                    .collect::<String>(),
            ));
        }
        assert!(
            failures.is_empty(),
            "退出序列夹具未全部通过（{} 个失败）：\n{}",
            failures.len(),
            failures
                .iter()
                .take(5)
                .cloned()
                .collect::<Vec<_>>()
                .join("\n")
        );
    }
}

#[cfg(test)]
mod char_boundary_tests {
    use super::*;
    use crate::style::{LineStyle, Span};

    /// P8e-16 崩溃复现：span 的字节偏移落在多字节字符中间时不得 panic。
    /// 真机报错：`end byte index 79 is not a char boundary; it is inside '…'`。
    #[test]
    fn span_offsets_inside_multibyte_char_do_not_panic() {
        // '…' 是 3 字节（E2 80 A6），让 span 的起点/终点都落在它内部
        let line = "abc…def";
        let ellipsis_start = 3; // '…' 起始字节
        let spans = vec![
            Span::new(0, ellipsis_start + 1, LineStyle::default()), // 终点在 '…' 内
            Span::new(ellipsis_start + 2, line.len(), LineStyle::default()), // 起点在 '…' 内
        ];
        let mut out = String::new();
        write_spans(&mut out, line, &spans, 0);
        // 关键断言：不 panic，且文本内容不丢
        let plain = strip_sgr(&out);
        assert!(plain.contains("abc"), "{plain:?}");
        assert!(plain.contains("def"), "{plain:?}");
    }

    fn strip_sgr(text: &str) -> String {
        let mut out = String::new();
        let mut chars = text.chars();
        while let Some(ch) = chars.next() {
            if ch == '\u{1b}' {
                for next in chars.by_ref() {
                    if next == 'm' {
                        break;
                    }
                }
                continue;
            }
            out.push(ch);
        }
        out
    }
}

#[cfg(test)]
mod cursor_marker_span_tests {
    use super::{diff_render_with_cursor_styled, shift_past_marker, DiffState, CURSOR_MARKER};
    use crate::style::{LineStyle, Span};

    /// 真机取证的字节形状：行内插入了光标标记（7 字节）与反显转义（8 字节），
    /// 该行的 span 偏移是按**带标记**的行算出来的。剥掉标记后若不修正，
    /// 最后一个 span 的 `end` 会越进行尾 `SEGMENT_RESET` 的 OSC 8 里，
    /// 渲染出 `…\e]8` + `\e[0m` + `;;\a` —— 屏幕上就是多出来的 `;;`。
    /// 这条用例复刻 `PI_TUI_OUTPUT_DUMP` 里抓到的 frame 11 形状。
    #[test]
    fn spans_are_shifted_after_cursor_marker_is_stripped() {
        let mut line = String::from(" pi v");
        line.push_str(CURSOR_MARKER);
        line.push_str("\u{1b}[7m0\u{1b}[0m");
        line.push_str(".87.1");
        let with_marker_len = line.len();
        let spans = vec![
            Span::new(1, 3, LineStyle::fg((0x8a, 0xbe, 0xb7)).bold()),
            Span::new(3, with_marker_len, LineStyle::fg((0x80, 0x80, 0x80))),
        ];
        let mut state = DiffState::new();
        let (out, _cursor) =
            diff_render_with_cursor_styled(&mut state, &[line], &[None], &[spans], 80, 24)
                .expect("渲染");
        let opens = out.matches("\u{1b}]8").count();
        let closes = out.matches("\u{1b}]8;;\u{7}").count();
        assert_eq!(opens, closes, "OSC 8 被 span 边界切开：{out:?}");
        assert!(
            !out.contains("\u{1b}]8\u{1b}[0m"),
            "OSC 8 被 span 复位切断：{out:?}"
        );
        assert!(!out.contains(";;\u{7};;"), "出现重复残片：{out:?}");
    }

    /// 偏移换算的边界：标记之前不动、标记内部收敛到标记起点、标记之后左移标记长度。
    #[test]
    fn shift_past_marker_covers_all_three_zones() {
        let index = 10;
        let len = CURSOR_MARKER.len();
        assert_eq!(shift_past_marker(0, index), 0);
        assert_eq!(shift_past_marker(index, index), index);
        assert_eq!(shift_past_marker(index + 1, index), index);
        assert_eq!(shift_past_marker(index + len, index), index);
        assert_eq!(shift_past_marker(index + len + 1, index), index + 1);
    }
}

#[cfg(test)]
mod ansi_span_tests {
    use super::{visible_width, write_spans};
    use crate::style::{LineStyle, Span};

    /// 行内含 OSC 8 时：转义原样保留、可见文本不变，span 仍按**纯文本**字节偏移生效。
    #[test]
    fn spans_align_through_escapes() {
        let line = "见 \u{1b}]8;;https://a.b\u{7}链接\u{1b}]8;;\u{7} 尾";
        // 纯文本 `见 链接 尾`（"见 "=4 字节，"链接"=6 字节，其后 " 尾"）。
        let spans = vec![Span::new(4, 10, LineStyle::default().bold())];
        let mut out = String::new();
        write_spans(&mut out, line, &spans, 40);
        assert!(
            out.contains("\u{1b}]8;;https://a.b\u{7}"),
            "OSC 8 起应保留：{out:?}"
        );
        assert!(out.contains("\u{1b}]8;;\u{7}"), "OSC 8 止应保留：{out:?}");
        // 可见文本与纯文本一致（转义不占列、不被吞）。
        let plain: String = {
            let mut text = String::new();
            let mut chars = out.chars().peekable();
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
                text.push(ch);
            }
            text
        };
        assert_eq!(plain, "见 链接 尾");
        assert_eq!(visible_width(&out), visible_width("见 链接 尾"));
        // bold 落在链接文字之前（链接首字之前）。
        let bold_at = out.find("\u{1b}[1m").expect("应有 bold");
        let link_at = out.find("链接").expect("应有链接文字");
        assert!(bold_at < link_at, "bold 应在链接文字之前：{out:?}");
    }

    /// 无转义的行：宽字符/ASCII 的可见宽度不变（改动前后一致）。
    #[test]
    fn plain_lines_keep_their_grid() {
        let line = " abcdef";
        let spans = vec![Span::new(2, 4, LineStyle::default().bold())];
        let mut out = String::new();
        write_spans(&mut out, line, &spans, 10);
        assert_eq!(visible_width(&out), 7);
        // 去掉 SGR 后与原文一致。
        assert!(out.ends_with("def"));
    }
}
