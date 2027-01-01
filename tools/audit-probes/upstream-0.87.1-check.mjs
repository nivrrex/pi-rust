// 上游 pi 0.87.1 已知问题/候选问题活体复核探针（只读运行，不改仓库文件）。
//
// 用法（推荐在带 tsx 的 TS 构建根执行，把 PI_REF_PACKAGES 指向本仓 ref 的 packages/）：
//   PI_REF_PACKAGES=/path/to/pi-rust/ref/pi-0.87.1/packages \
//   node --preserve-symlinks --import ./node_modules/tsx/dist/loader.mjs \
//     tools/audit-probes/upstream-0.87.1-check.mjs <tokens|paste|keys|keys_default|context|blocks>
import path from "node:path";

const mode = process.argv[2];
const localDefault = path.resolve(process.cwd(), "ref/pi-0.87.1/packages");
// 裸 `ref/pi-0.87.1/packages` 目录本身不含 node_modules；用 `ln -s <本仓>/ref/pi-0.87.1/packages <带node_modules的checkout>/ref-pkgs`
// 指向同一批文件，并保持 `--preserve-symlinks`，Node 才能沿 <带node_modules的checkout>/node_modules 解析第三方包。
const pkgs = process.env.PI_REF_PACKAGES || localDefault;
const fromPkgs = (rel) => import(path.resolve(pkgs, rel));

if (mode === "tokens") {
  const { estimateTokens } = await fromPkgs("coding-agent/src/core/compaction/compaction.ts");
  const big = "x".repeat(40000);
  const base = { role: "bashExecution", command: "!!big", exitCode: 0, cancelled: false, truncated: false, fullOutputPath: undefined, timestamp: 1 };
  const excluded = estimateTokens({ ...base, output: big, excludeFromContext: true });
  const included = estimateTokens({ ...base, output: big, excludeFromContext: false });
  console.log(JSON.stringify({ excluded, included, outputChars: big.length }));
} else if (mode === "paste") {
  const { Editor } = await fromPkgs("tui/src/components/editor.ts");
  const tui = new Proxy({}, { get: (_t, p) => (p === "terminal" ? { columns: 80, rows: 24 } : () => undefined) });
  const theme = new Proxy({ borderColor: (s) => s }, { get: (t, p) => (p in t ? t[p] : (s) => String(s)) });
  const ed = new Editor(tui, theme, {});
  ed.pastes = new Map([[1, { text: "first pasted body" }], [2, { text: "second pasted body" }]]);
  ed.pasteCounter = 2;
  const first = "[paste #1]";
  ed.state.lines = [`${first} [paste #2]`];
  ed.state.cursorLine = 0;
  ed.state.cursorCol = first.length;
  ed.handleBackspace();
  console.log(JSON.stringify({ lines: ed.state.lines, remainingIds: [...ed.pastes.keys()] }));
} else if (mode === "keys") {
  const K = await fromPkgs("tui/src/keys.ts");
  const seqs = ["\x1b[15;2~", "\x1b[15;5~", "\x1b[24;3~", "\x1b[1;5P", "\x1b[1;2S", "\x1b[15~"];
  console.log(JSON.stringify(seqs.map((seq) => ({ seq, parseKey: K.parseKey(seq) ?? null }))));
} else if (mode === "context") {
  const { buildContextEntries } = await fromPkgs("coding-agent/src/core/session-manager.ts");
  const build = (n) => {
    const entries = [{ type: "session", version: 3, id: "root", timestamp: new Date(0).toISOString(), cwd: "/tmp" }];
    const byId = new Map([["root", entries[0]]]);
    let prev = "root";
    for (let i = 0; i < n; i++) {
      const id = `e${i}`;
      const e = { type: "message", id, parentId: prev, timestamp: new Date(i).toISOString(), message: { role: "user", content: "x", timestamp: i } };
      entries.push(e); byId.set(id, e); prev = id;
    }
    return { entries, byId, leaf: prev };
  };
  const small = build(1000);
  const large = build(Number(process.env.LARGE_N || 1500000));
  let largeResult;
  try {
    const r = buildContextEntries(large.entries, large.leaf, large.byId);
    largeResult = { ok: true, length: r.length };
  } catch (e) {
    largeResult = { ok: false, name: e?.name, message: String(e?.message ?? e) };
  }
  console.log(JSON.stringify({ smallLength: buildContextEntries(small.entries, small.leaf, small.byId).length, largeResult }));
} else if (mode === "blocks") {
  const { Markdown } = await fromPkgs("tui/src/components/markdown.ts");
  const theme = new Proxy({ highlightCode: undefined, codeBlockIndent: "  " }, { get: (t, p) => (p in t ? t[p] : (s) => String(s)) });
  for (const shape of ["single", "multi"]) {
    const rows = [];
    for (const depth of [8, 10, 12, 14, 16, 18]) {
      const src = shape === "single" ? `${"> ".repeat(depth)}hello` : Array.from({ length: 4 }, (_, i) => `${"> ".repeat(depth)}p${i}`).join("\n\n");
      const t0 = performance.now();
      const lines = new Markdown(src, 0, 0, theme).render(60);
      rows.push({ depth, lines: lines.length, ms: +(performance.now() - t0).toFixed(2) });
    }
    console.log(`${shape}: ${JSON.stringify(rows)}`);
  }
} else {
  console.error("mode must be one of tokens|paste|keys|context|blocks");
  process.exit(2);
}
