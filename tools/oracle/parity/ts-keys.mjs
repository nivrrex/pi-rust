#!/usr/bin/env node
// 键名解析对拍夹具：ref `tui/src/keys.ts` 的 `parseKey`/`matchesKey`。
// 输出 fixtures/parity-keys/cases.json（[{data, key, matches:{keyId:bool}}]）
import fs from "node:fs/promises";
import path from "node:path";
import { pathToFileURL } from "node:url";

const REF = new URL("../../../ref/pi-0.87.1/packages", import.meta.url).pathname;
const { parseKey, matchesKey, setKittyProtocolActive } = await import(
  pathToFileURL(`${REF}/tui/src/keys.ts`).href
);

const DATA = [
  "\r", "\n", "\t", " ", "\u0000", "\u007f", "\u0008",
  "\u0001", "\u0003", "\u0004", "\u0007", "\u000b", "\u000c", "\u001a",
  "\u001b",
  "\u001b[A", "\u001b[B", "\u001b[C", "\u001b[D",
  "\u001b[H", "\u001b[F", "\u001b[1~", "\u001b[2~", "\u001b[3~", "\u001b[4~", "\u001b[5~", "\u001b[6~",
  "\u001b[1;2A", "\u001b[1;5A", "\u001b[1;3B", "\u001b[1;5C", "\u001b[1;2D",
  "\u001b[Z", "\u001bOP", "\u001bOQ", "\u001bOR", "\u001bOS",
  "\u001b[15~", "\u001b[17~", "\u001b[18~", "\u001b[19~", "\u001b[20~", "\u001b[21~", "\u001b[23~", "\u001b[24~",
  "\u001ba", "\u001bA", "\u001b1", "\u001b ", "\u001b\r", "\u001b\u007f", "\u001b\u0008",
  "\u001b[97;5u", "\u001b[13u", "\u001b[27u", "\u001b[97;1:3u", "\u001b[99;5u",
  "\u001b[3;5~", "\u001b[1;2P", "\u001b[200~", "\u001b[201~",
  "\u001b[97;2u", "\u001b[65;2u", "\u001b[32u",
  "\u001b[1063;5u", "\u001b[109;1u",
];

const KEY_IDS = [
  "enter", "shift+enter", "tab", "shift+tab", "space", "backspace", "escape",
  "up", "down", "left", "right", "home", "end", "delete", "pageUp", "pageDown",
  "f1", "f5", "f12", "ctrl+a", "ctrl+c", "ctrl+d", "ctrl+z", "alt+a", "alt+1",
  "shift+up", "ctrl+up", "alt+up", "shift+left", "ctrl+shift+left",
];

const cases = [];
for (const data of DATA) {
  for (const kitty of [false, true]) {
    setKittyProtocolActive(kitty);
    const key = parseKey(data);
    const matches = {};
    for (const id of KEY_IDS) matches[id] = matchesKey(data, id);
    cases.push({ data, kitty, key: key ?? null, matches });
  }
}
setKittyProtocolActive(false);
const dir = path.resolve("fixtures/parity-keys");
await fs.mkdir(dir, { recursive: true });
await fs.writeFile(path.join(dir, "cases.json"), JSON.stringify(cases, null, 2));
console.error(`✔ ${cases.length} 个键位用例 -> ${dir}/cases.json`);
