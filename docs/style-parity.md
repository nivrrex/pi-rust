# 样式层逐格对拍：口径、工具与实现约定

本文说明 pi-rs 与上游 pi 0.87.1 在 TUI 样式层（SGR：前景/背景/粗体/斜体/暗淡/反显）
逐格对拍的度量口径、复现方法、渲染架构中的关键约定，以及已知的不可归零差异。

文本层逐帧对拍当前全绿；样式层为独立的逐格比较（见 §5）。

## 1. 一「格」的定义

终端屏幕是 `rows × cols` 的格阵（如 100×30 = 3000 格）。每格除字符外还带
`fg` / `bg` / `bold` / `italic` / `dim` / `inverse` 六个属性。

- **文本层**（`tools/difftest/compare-tui.mjs`）：只比字符。
- **样式层**（`tools/difftest/compare-style.mjs`）：在文本层判 `same` 之后逐格比上述属性。
  "差异格数"是全量语料里所有 `STYLE` 场景属性不一致格数的累加，不是场景数或屏数。

典型量级：一个满宽行 = 100 格；整块内容上下移 1 行 = 100～200 格；
某行整行配色不同 = 约 100 格；一行里几格（前导空格、一列关键字段）= 2～20 格。

## 2. 复现命令

```sh
# 上游 TS 包（路径自备）
export PI_TS_SHORT=<短路径>/cli.js
export PI_TS_LONG=<157 字符长路径>/cli.js   # 与 golden 录制路径同长，否则 T10/T52 有 0.1pp 假差

# 全量文本层
./scripts/regress-tui.sh --runs 1 --jobs 4

# 全量文本 + 样式层
STYLE_CHECK=1 ./scripts/regress-tui.sh --runs 1 --jobs 4
THEME=light STYLE_CHECK=1 ./scripts/regress-tui.sh --runs 1 --jobs 4
THEME=truecolor STYLE_CHECK=1 ./scripts/regress-tui.sh --runs 1 --jobs 4
```

`regress-tui.sh` 每个场景输出 `same` / `different` / `STYLE` / `nogolden` / `runfail`。
`STYLE` 表示文本一致但样式有差异；总格数 = 各 `STYLE` 场景差异格数之和。

单场景手工复现（示例 T44）：

```sh
node tools/difftest/run-tui.mjs --scenario scenarios-tui/T44-tree-keys.json --out /tmp/rt-T44
node tools/difftest/compare-style.mjs \
  --left golden-tui/T44-tree-keys/run-1/raw.bin \
  --right /tmp/rt-T44/run-1/raw.bin --cols 100 --rows 30
```

场景的 `cols/rows` 以 `scenarios-tui/<name>.json` 的 `tui.cols/rows` 为准（默认 100×30）；
用错尺寸会得出完全不同的结论。

## 3. 比较口径

1. **文本层红线**：`different` 恒为 0。样式改动若导致文本层翻红，应回退并检查与行写出路径的耦合。
2. **易变值掩码**：`compare-style.mjs` 的 `volatileMask()` 会把 `/tmp/tui-*`、UUID、ISO 时间戳、
   耗时/速率/年龄、spinner、`--session-dir` 整行掩码。掩码格只跳过 `ch`，样式仍比较。
3. **snapshot 截断**：默认按各自 `meta.json` 里最后一个 `snapshotOffsets` 偏移（回退到最后一个
   `\x1b[?2026l` 帧边界）截断；任一侧没有偏移则都不截（`--no-trim` 可关）。
4. **私有模式 CSI 不是 SGR**：`\x1b[>4;2m` 也以 `m` 结尾；比较器按 `/^[?<>=]/` 排除，
   避免把参数 `2` 误当 `dim`。
5. **总数会抖**：同一场景重复跑时，总数随快照时刻、易变文本、会话路径波动；
   判断修复效果以按签名分类的逐格计数为准。
6. **`same` 是逐格全等**：比较器不设允许误差。

## 4. 渲染架构与关键约定

调用链（`crates/pi-tui/src/lib.rs` → `crates/pi-tui/src/diff.rs`）：

```
render_all(_cached_styled)
  ├─ render_all_cached_styled_inner: 生成 lines + 行级 styles + 行内 spans
  ├─ apply_chrome_styles: 按行文本匹配给整行样式（默认色/边框/dim/muted…）
  ├─ markdown_styles 覆盖
  ├─ header_spans: 头部多色分段（开始屏、Model scope 等）
  ├─ 合并 out_spans（tool_header/markdown/面板）
  └─ 兜底：所有 span 缺 bg 时继承行级 bg
diff_render / write_spans
```

样式属性有两套并存机制，**有 span 时行级样式被忽略**：

- **行级样式**（`styles[i]`）：整行一个 `LineStyle`，用于无 span 的行。行首 1 列
  （`Box(1,1)` padding）只染底色；其余前导空格在 `lead >= 2` 时才染。
- **行内分段**（`spans[i]`）：同一行多段色（启动提示、`[Context]` 段、工具头、面板行…）。
  未被 span 覆盖的格是 `None`（无前景无底色）；`render_all` 末尾的兜底只把行级 `bg`
  填进"缺 bg"的 span，不填 fg。

**padding（补位空格）规则**（`write_spans`）：

- 逐格写出时，遇到带 `bg` 的格就把它的样式记为 `last_background`（不看有没有 fg）；
- 行尾若 `used < width`，用 `padding_style(last_background)` 写补位空格：只带底色、不带前景；
- 行已被补齐到整宽（`len == cols`）时不触发补位；未被 span 覆盖的格保持 `None`。

由此产生的三个具体约定：

1. **树选中行**（`› ⊞ • [system]`）：`selectedBg` 只铺到文字末尾、行尾 `bg=null`。
   `TreeSelector::lines()` 不补齐；渲染入口用 `pad_tree_selected()` 把选中行补到整宽，
   底色 span 只覆盖 `0..trim_end`。`NamedPanelLines for TreeSelector::panel_lines` 也必须
   走同一个补齐函数（所有面板打开点共用 `open_resume_panel`）。
2. **引用行**（markdown `> …`）：同深度、且下一行也有文字的非末行，TS 在换行处不闭合 SGR
   ⇒ 补位空格继承 `muted`。折行循环里把该行补到整宽并给补位段加 `muted` span；
   纯 ` │` 空引用行与嵌套引用不补。
3. **工具块 / 技能块**：底色铺满整宽（含补位）；块前 `Spacer(1)` 无底色、块内 `Box(1,1)`
   顶 padding 有底色；扩展渲染块首行属于块外 spacer，置 `None`。

**面板 span 通道**（`crates/pi-cli/src/tui.rs`）：

- `state.panel = Option<(PanelPlacement, Vec<String>)>` 存纯文本；需要分段色时用
  `open_panel_with_spans(placement, lines, spans)`（行号相对面板首行）。
- 各 selector 的分段由 `panel_spans_for(&lines, palette)` 计算。`/tree`、`/model`、
  `/settings`、子菜单、`prompt.lines()` 等打开点统一走 `open_below_editor_panel()`
  （或 `open_resume_panel()`，额外带命名行号上 `warning`）。
- 调试时可在 `TuiState::open_panel` 临时加 `Backtrace::force_capture()`（env 门控）定位调用点。
- **同名行覆盖**：`panel_spans` 按行号赋值；同一行追加 span 必须合并进已有项。
- **面板光标**：`TuiState::panel_cursor: Option<(row, col)>` + `marker_apply()` 插入
  `CURSOR_MARKER` 与反显块（`/settings` 搜索框列 = `2 + 搜索词长度`；摘要输入面板 =
  第一条整宽边框的下一行、列 0）。
- **字节偏移**：所有 `Span{start,end}` 按字节计（`›`、`•`、`│`、`─` 等各 3 字节）；
  按字符数算偏移会切坏多字节字符。

## 5. 当前基线与剩余差异

| 指标 | 数值 |
|---|---|
| 文本层 dark（149 场景） | `same=125 different=0 nogolden=23 runfail=0` |
| 文本层 light / truecolor | 27/27、7/7 全绿 |
| 样式层 dark | `same=81 different=0 style=44 nogolden=23 runfail=0`，总差异格 814 |

剩余 814 格的组成：

- **粗体属性在局部重绘帧的差异（未复刻，见 `LIMITATIONS.md` §5）**：上游主屏写回器在增量
  重绘单行时会丢 `\x1b[1m`，`/resume` 标题与 `pi v0.87.1` 头行在不同场景 bold 属性相反；
  pi-rs 整行发射、总是带属性。
- **少量行内分段细节**：`/resume` 右列/标题 `dim`、树行类型 `dim`、嵌套引用、`/` 补全列表、
  删除确认行等散点。
- **易变文本**：路径、年龄、UUID 类单元格的字符本身不同（样式掩码已覆盖大部分）。

## 6. 定位手法

按签名聚合比看总数有效。签名示例：

```
412 fg|ch=SP|ts="i188"/"i22"|rs=null/"i22"
199 fg|ch=─|ts=i239/-|rs=null/-
193 fg|ts=i241/i59|rs=null/i59
188 bold|ts=null/-|rs=null/-B
```

逐格取样脚本模板（放 `/tmp`，不提交）：

```js
import { renderStyledScreen, trimmedTexts } from "<repo>/tools/difftest/compare-style.mjs";
const [left, right] = trimmedTexts(a, b, false);
const A = renderStyledScreen(left, cols, rows), B = renderStyledScreen(right, cols, rows);
// 扫 A[r][c] 与 B[r][c] 的 fg/bg/bold/italic/dim/inverse，按 row/字段聚合
```

排查顺序：

1. 看首个差异的 row/col/字符，判断是错位（整块上下移、多/少行）还是着色；
2. 错位 → 查空行/布局（`apply_chrome_styles` 空行继承、各 item 前后空行、面板前 `Spacer(1)`）；
3. 着色 → 逐格取样两侧 fg/bg/bold，确认对应 chrome 规则、span 或 `header_spans`；
4. 面板行 → 确认该打开路径是否走 helper（见 §4 面板通道）；
5. 用 `STYLE_CHECK=1` 全量复跑，比对逐场景 total 有无回归。

## 7. 工程纪律

- 行为改动先落失败用例，再改实现；不得删除、放宽或 `#[ignore]` 测试。
- 接受样式修复前做反向验证：退化修复后用例必须变红。
- 关闭改动前跑全量门禁：`cargo nextest run`（全量）、
  `cargo clippy --workspace --all-targets -- -D warnings`、`scripts/lint-banned.sh`
  （禁止 `_ =>` 通配与 `unwrap/expect/panic/unsafe`）、`scripts/check-hash-order.sh`、
  `scripts/check-ctx-model-shape.sh`、`scripts/check-repo-conventions.sh`、
  `node scripts/check-scenarios.mjs`、`node --test tools/difftest/test/*.test.mjs`。
- 修改 `diff.rs` 的行写出路径（padding / lead / 整行样式）会影响文本层：先记录受影响的
  `same` 场景列表，改后逐场景核对。

## 8. 相关文件

- `tools/difftest/compare-style.mjs`、`compare-tui.mjs`、`run-tui.mjs`、`pty-helper.py`
- `scripts/regress-tui.sh`（`STYLE_CHECK` / `THEME`）
- `crates/pi-tui/src/{lib.rs,diff.rs,style.rs,theme.rs}`
- `crates/pi-cli/src/tui.rs`（`panel_spans_for`、`open_below_editor_panel*`、`pad_tree_selected`）
- `golden-tui/<场景>/run-1/raw.bin`、`scenarios-tui/<场景>.json`
- `ref/pi-0.87.1/`（上游行为规格）
