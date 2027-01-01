#!/usr/bin/env node
// 用 ref 的 TS 实现（node 直接跑 .ts）向本地 mock 发请求，原样捕获请求体。
// 输出：fixtures/parity-requests/<name>.json（{url, method, headers, body}）
// 用法：node tools/oracle/parity/ts-capture.mjs [caseName...]
import http from "node:http";
import fs from "node:fs/promises";
import path from "node:path";
import { pathToFileURL } from "node:url";
import { CASES, REF } from "./cases.mjs";

const OUT = path.resolve("fixtures/parity-requests");
const only = process.argv.slice(2);

const SSE = {
  "openai-completions": 'data: {"id":"1","object":"chat.completion.chunk","created":0,"model":"mock-model","choices":[{"index":0,"delta":{"content":"x"},"finish_reason":"stop"}]}\n\ndata: [DONE]\n\n',
  "openai-responses": 'event: response.completed\ndata: {"type":"response.completed","response":{"id":"r1","object":"response","status":"completed","output":[],"parallel_tool_calls":false,"tool_choice":"auto","tools":[]}}\n\n',
  "anthropic-messages": 'event: message_start\ndata: {"type":"message_start","message":{"id":"m1","type":"message","role":"assistant","model":"mock-model","content":[],"stop_reason":null,"stop_sequence":null,"usage":{"input_tokens":1,"output_tokens":0}}}\n\nevent: message_stop\ndata: {"type":"message_stop"}\n\n',
};

const captured = [];
const server = http.createServer((req, res) => {
  const chunks = [];
  req.on("data", (c) => chunks.push(c));
  req.on("end", () => {
    const body = Buffer.concat(chunks).toString("utf8");
    captured.push({
      url: req.url,
      method: req.method,
      headers: req.headers,
      body,
    });
    const api = req.url.includes("/messages")
      ? "anthropic-messages"
      : req.url.includes("/responses")
        ? "openai-responses"
        : "openai-completions";
    res.writeHead(200, { "content-type": "text/event-stream" });
    res.end(SSE[api]);
  });
});
await new Promise((r) => server.listen(0, "127.0.0.1", r));
const port = server.address().port;

const mods = {
  "openai-completions": await import(pathToFileURL(`${REF}/ai/src/api/openai-completions.ts`).href),
  "openai-responses": await import(pathToFileURL(`${REF}/ai/src/api/openai-responses.ts`).href),
  "anthropic-messages": await import(pathToFileURL(`${REF}/ai/src/api/anthropic-messages.ts`).href),
};

await fs.mkdir(OUT, { recursive: true });
const names = [];
for (const kase of CASES) {
  if (only.length && !only.includes(kase.name)) continue;
  const model = { ...kase.model };
  model.baseUrl = String(model.baseUrl).replace("PORT", String(port));
  model.api = kase.api;
  model.provider = model.provider ?? "mock";
  model.name = model.name ?? "Mock";
  model.input = model.input ?? ["text", "image"];
  model.output = model.output ?? ["text"];
  model.contextWindow = model.contextWindow ?? 128000;
  model.maxTokens = model.maxTokens ?? 4096;
  const options = { apiKey: "sk-mock", ...(kase.options ?? {}) };
  const ctx = { messages: kase.context.messages };
  if (kase.sections) {
    // 结构化提示：content 为空、正文在 sections（ref system-prompt.ts:184-192）
    const head = ctx.messages[0];
    ctx.messages[0] = { ...head, content: "", sections: kase.sections };
  }
  const before = captured.length;
  const mod = mods[kase.api];
  try {
    // coding-agent 走的是 `streamSimple`（core/sdk.ts:385）；pi-rs 的客户端等价于它
    // （自己补 apiKey、model.maxTokens、思考等级夹紧）。
    const stream = mod.streamSimple(model, ctx, options);
    // 把事件流读干净，避免未处理错误；请求在 stream() 返回时就已开始发送。
    for await (const _event of stream) { /* drain */ }
  } catch (error) {
    // 请求可能已经发出；错误只影响响应解析。
    process.stderr.write(`  (${kase.name}) captured-with-error: ${String(error.message).split("\n")[0]}\n`);
  }
  // 等请求真正落地（SDK 可能异步建连）。
  for (let i = 0; i < 200 && captured.length === before; i += 1) await new Promise((r) => setTimeout(r, 10));
  const req = captured[before];
  if (!req) {
    console.error(`!! ${kase.name} 没有捕获到请求`);
    process.exitCode = 1;
    continue;
  }
  const keep = {};
  for (const [k, v] of Object.entries(req.headers)) {
    if (["host", "content-length", "connection", "accept-encoding"].includes(k)) continue;
    keep[k] = v;
  }
  await fs.writeFile(`${OUT}/${kase.name}.json`, JSON.stringify({ url: req.url, method: req.method, headers: keep, body: req.body }, null, 2));
  names.push(kase.name);
  console.error(`✓ ${kase.name} ${req.method} ${req.url} (${req.body.length}B)`);
}
await fs.writeFile(`${OUT}/index.json`, JSON.stringify(names, null, 2));
server.close();
console.error(`捕获 ${names.length} 个请求 -> ${OUT}`);
