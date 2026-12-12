#!/usr/bin/env node
// 用 ref 的 TS `transformMessages` 生成"消息转换"期望（ref `ai/src/api/transform-messages.ts`）。
// 输出：fixtures/parity-messages/cases.json（[{name, model, input, output}]）
import fs from "node:fs/promises";
import path from "node:path";
import { pathToFileURL } from "node:url";

const REF = new URL("../../../ref/pi-0.87.1/packages", import.meta.url).pathname;
const { transformMessages } = await import(
  pathToFileURL(`${REF}/ai/src/api/transform-messages.ts`).href
);

const text = (t) => ({ type: "text", text: t });
const user = (content) => ({ role: "user", content, timestamp: 0 });
const assistant = (content, extra = {}) => ({
  role: "assistant",
  content,
  api: "openai-completions",
  provider: "mock",
  model: "mock-model",
  usage: { input: 1, output: 1, cacheRead: 0, cacheWrite: 0, totalTokens: 2, cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, total: 0 } },
  stopReason: "stop",
  timestamp: 0,
  ...extra,
});
const toolCall = (id, name = "read", args = { path: "a.txt" }) => ({ type: "toolCall", id, name, arguments: args });
const toolResult = (id, content, extra = {}) => ({
  role: "toolResult",
  toolCallId: id,
  toolName: "read",
  content,
  isError: false,
  timestamp: 0,
  ...extra,
});

const visionModel = { id: "mock-model", api: "openai-completions", provider: "mock", input: ["text", "image"], output: ["text"], reasoning: false };
const textModel = { ...visionModel, input: ["text"] };

const CASES = [
  { name: "text-only", model: visionModel, input: [user([text("hi")]), assistant([text("hello")])] },
  {
    name: "paired-tool-call",
    model: visionModel,
    input: [
      user([text("read it")]),
      assistant([toolCall("call_1")], { stopReason: "toolUse" }),
      toolResult("call_1", [text("body")]),
    ],
  },
  {
    name: "orphan-tool-call",
    model: visionModel,
    input: [user([text("read it")]), assistant([toolCall("call_1")], { stopReason: "toolUse" })],
  },
  {
    name: "orphan-tool-result",
    model: visionModel,
    input: [user([text("hi")]), toolResult("call_9", [text("stray")])],
  },
  {
    name: "assistant-error-dropped",
    model: visionModel,
    input: [
      user([text("hi")]),
      assistant([text("")], { stopReason: "error", errorMessage: "boom" }),
      user([text("again")]),
    ],
  },
  {
    name: "assistant-aborted-dropped",
    model: visionModel,
    input: [user([text("hi")]), assistant([text("partial")], { stopReason: "aborted" })],
  },
  {
    name: "non-vision-user-image",
    model: textModel,
    input: [user([text("look"), { type: "image", mimeType: "image/png", data: "AAA" }])],
  },
  {
    name: "non-vision-tool-image",
    model: textModel,
    input: [
      user([text("read")]),
      assistant([toolCall("call_1")], { stopReason: "toolUse" }),
      toolResult("call_1", [{ type: "image", mimeType: "image/png", data: "AAA" }]),
    ],
  },
  {
    name: "duplicate-tool-ids",
    model: visionModel,
    input: [
      user([text("a")]),
      assistant([toolCall("call_1")], { stopReason: "toolUse" }),
      toolResult("call_1", [text("one")]),
      assistant([toolCall("call_1")], { stopReason: "toolUse" }),
      toolResult("call_1", [text("two")]),
    ],
  },
  {
    name: "thinking-replay-same-model",
    model: visionModel,
    input: [
      user([text("think")]),
      assistant([{ type: "thinking", thinking: "hmm", thinkingSignature: "sig" }, text("done")]),
      user([text("again")]),
    ],
  },
  {
    name: "thinking-replay-other-model",
    model: visionModel,
    input: [
      user([text("think")]),
      assistant([{ type: "thinking", thinking: "hmm", thinkingSignature: "sig" }, text("done")], { model: "other-model" }),
      user([text("again")]),
    ],
  },
  {
    name: "pending-assistant",
    model: visionModel,
    input: [user([text("hi")]), assistant([text("")], { stopReason: "pending" })],
  },
  {
    name: "tool-call-empty-arguments",
    model: visionModel,
    input: [
      user([text("go")]),
      assistant([toolCall("call_1", "ls", {})], { stopReason: "toolUse" }),
      toolResult("call_1", [text("listing")]),
    ],
  },
];

const out = [];
for (const kase of CASES) {
  const output = transformMessages(kase.input, kase.model);
  out.push({ name: kase.name, model: kase.model, input: kase.input, output });
}
const dir = path.resolve("fixtures/parity-messages");
await fs.mkdir(dir, { recursive: true });
await fs.writeFile(path.join(dir, "cases.json"), JSON.stringify(out, null, 2));
console.error(`✔ ${out.length} 个消息转换用例 -> ${dir}/cases.json`);
