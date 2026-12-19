#!/usr/bin/env node
// 文本宽度/换行对拍夹具：ref `tui/src/utils.ts`。
// 输出 fixtures/parity-tui-width/cases.json
import fs from "node:fs/promises";
import path from "node:path";
import { pathToFileURL } from "node:url";

const REF = new URL("../../../ref/pi-0.87.1/packages", import.meta.url).pathname;
const { visibleWidth, wrapTextWithAnsi, truncateToWidth, sliceByColumn } = await import(
  pathToFileURL(`${REF}/tui/src/utils.ts`).href
);

const TEXTS = [
  "hello world",
  "",
  "中文文本测试",
  "mixed 中文 and english",
  "\u001b[31mred\u001b[0m text",
  "a".repeat(30),
  "word ".repeat(10).trim(),
  "emoji 😀😀 test",
  "tab\there",
  "combining é vs e\u0301",
  "日本語のテキストは幅が広い",
  "long-line-without-spaces-abcdefghijklmnopqrstuvwxyz",
];
const WIDTHS = [1, 5, 10, 17, 40];

const out = [];
for (const text of TEXTS) {
  for (const width of WIDTHS) {
    out.push({
      text,
      width,
      visible: visibleWidth(text),
      wrapped: wrapTextWithAnsi(text, width),
      truncated: truncateToWidth(text, width),
      sliced: sliceByColumn(text, 0, width),
    });
  }
}
const dir = path.resolve("fixtures/parity-tui-width");
await fs.mkdir(dir, { recursive: true });
await fs.writeFile(path.join(dir, "cases.json"), JSON.stringify(out, null, 2));
console.error(`✔ ${out.length} 个宽度用例 -> ${dir}/cases.json`);
