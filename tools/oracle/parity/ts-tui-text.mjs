#!/usr/bin/env node
// tui 纯文本函数对拍夹具：ref `tui/src/fuzzy.ts` 与 `tui/src/word-navigation.ts`。
// 输出 fixtures/parity-tui-text/cases.json
import fs from "node:fs/promises";
import path from "node:path";
import { pathToFileURL } from "node:url";

const REF = new URL("../../../ref/pi-0.87.1/packages", import.meta.url).pathname;
const { fuzzyMatch } = await import(pathToFileURL(`${REF}/tui/src/fuzzy.ts`).href);
const { findWordBackward, findWordForward } = await import(
  pathToFileURL(`${REF}/tui/src/word-navigation.ts`).href
);

const FUZZY = [
  ["abc", "abc"], ["abc", "a_b_c"], ["abc", "xyz"], ["", "abc"], ["abc", ""],
  ["claude", "claude-code"], ["cc", "claude-code"], ["src", "src/main.rs"],
  ["READ", "read_file.py"], ["a", "A"], ["zzz", "a-b-c"],
];
const WORDS = [
  "hello world", "hello-world foo_bar", "  leading", "trailing  ", "a.b.c", "", "中文 文本",
  "camelCaseWord", "under_score", "punct!?end",
];

const out = {
  fuzzy: FUZZY.map(([query, text]) => ({ query, text, result: fuzzyMatch(query, text) ?? null })),
  words: WORDS.map((text) => {
    const backward = [];
    const forward = [];
    for (let i = 0; i <= text.length; i += 1) {
      backward.push({ i, pos: findWordBackward(text, i) });
      forward.push({ i, pos: findWordForward(text, i) });
    }
    return { text, backward, forward };
  }),
};
const dir = path.resolve("fixtures/parity-tui-text");
await fs.mkdir(dir, { recursive: true });
await fs.writeFile(path.join(dir, "cases.json"), JSON.stringify(out, null, 2));
console.error(`✔ fuzzy ${out.fuzzy.length} / words ${out.words.length} -> ${dir}/cases.json`);
