// 差分对拍用例：同一份输入分别喂给 ref 的 TS 实现与 pi-rs，比同一件事
// （请求体逐字节、URL、关键头）。
//
// 输入形状**按 ref 0.87.1 的 transcript**：system 是 `messages[0]`，正文在 `content`/
// `sections`，工具定义挂在 `toolsAdded` 上（types.ts:491-507）。

export const REF = new URL("../../../ref/pi-0.87.1/packages", import.meta.url).pathname;

const text = (t) => ({ type: "text", text: t });
const user = (content) => ({ role: "user", content, timestamp: 0 });
const sys = (content, toolsAdded) => ({
  role: "system",
  content,
  timestamp: 0,
  ...(toolsAdded ? { toolsAdded } : {}),
});
const usage = { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, totalTokens: 0, cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, total: 0 } };
const assistant = (content, extra = {}) => ({
  role: "assistant",
  content,
  timestamp: 0,
  model: "mock-model",
  api: "openai-completions",
  provider: "mock",
  usage,
  stopReason: "stop",
  ...extra,
});
const toolResult = (id, name, content, isError = false) => ({
  role: "toolResult",
  toolCallId: id,
  toolName: name,
  content,
  isError,
  timestamp: 0,
});

const READ_TOOL = {
  name: "read",
  description: "Read a file.",
  parameters: { type: "object", properties: { path: { type: "string" } }, required: ["path"] },
};

const model = (extra = {}) => ({
  id: "mock-model",
  name: "Mock",
  api: "openai-completions",
  provider: "mock",
  baseUrl: "http://127.0.0.1:PORT/v1",
  reasoning: false,
  input: ["text", "image"],
  output: ["text"],
  contextWindow: 128000,
  maxTokens: 4096,
  ...extra,
});

export const CASES = [
  {
    name: "oc-text-basic",
    api: "openai-completions",
    model: model(),
    context: { messages: [sys("You are a mock."), user([text("hello")])] },
      },
  {
    name: "oc-tools",
    api: "openai-completions",
    model: model(),
    context: { messages: [sys("sys", [READ_TOOL]), user([text("read a.txt")])] },
  },
  {
    name: "oc-tool-flow",
    api: "openai-completions",
    model: model(),
    context: { messages: [
      sys("sys", [READ_TOOL]),
      user([text("read it")]),
      assistant([{ type: "toolCall", id: "call_1", name: "read", arguments: { path: "a.txt" } }], { stopReason: "toolUse" }),
      toolResult("call_1", "read", [text("file body")]),
    ] },
  },
  {
    name: "oc-image",
    api: "openai-completions",
    model: model(),
    context: { messages: [sys("sys"), user([text("look"), { type: "image", mimeType: "image/png", data: "iVBORw0KGgo=" }])] },
  },
  {
    name: "oc-reasoning",
    api: "openai-completions",
    model: model({ reasoning: true }),
    context: { messages: [sys("sys"), user([text("think")])] },
    options: { reasoning: "high" },
  },
  {
    name: "oc-reasoning-replay",
    api: "openai-completions",
    model: model({ reasoning: true }),
    context: { messages: [
      sys("sys"),
      user([text("think")]),
      assistant([{ type: "thinking", thinking: "hmm", thinkingSignature: "sig" }, text("done")], { reasoning: true }),
      user([text("again")]),
    ] },
    options: { reasoning: "medium" },
  },
  {
    name: "oc-cache-long",
    api: "openai-completions",
    model: model(),
    context: { messages: [sys("sys"), user([text("one")]), assistant([text("two")]), user([text("three")])] },
    options: { cacheRetention: "long", sessionId: "sess-9" },
  },
  {
    name: "oc-mid-convo-system",
    api: "openai-completions",
    model: model(),
    context: { messages: [
      sys("sys"),
      user([text("a")]),
      { role: "system", content: "", sections: { addendum: "<addendum>\nmore\n</addendum>" }, timestamp: 1 },
      user([text("b")]),
    ] },
  },
  {
    name: "oc-sections",
    api: "openai-completions",
    model: model(),
    context: { messages: [sys("", [], ), user([text("hi")])] },
    sections: { preamble: "You are a mock.", cwd: "<cwd>\n/tmp\n</cwd>" },
  },

  {
    name: "or-text-basic",
    api: "openai-responses",
    model: model({ api: "openai-responses" }),
    context: { messages: [sys("You are a mock."), user([text("hello")])] },
      },
  {
    name: "or-tools",
    api: "openai-responses",
    model: model({ api: "openai-responses" }),
    context: { messages: [sys("sys", [READ_TOOL]), user([text("read a.txt")])] },
  },
  {
    name: "or-tool-flow",
    api: "openai-responses",
    model: model({ api: "openai-responses" }),
    context: { messages: [
      sys("sys", [READ_TOOL]),
      user([text("read it")]),
      assistant([{ type: "toolCall", id: "call_1", name: "read", arguments: { path: "a.txt" } }], { api: "openai-responses", stopReason: "toolUse" }),
      toolResult("call_1", "read", [text("file body")]),
    ] },
  },
  {
    name: "or-reasoning",
    api: "openai-responses",
    model: model({ api: "openai-responses", reasoning: true }),
    context: { messages: [sys("sys"), user([text("think")])] },
    options: { reasoning: "medium" },
  },

  {
    name: "am-text-basic",
    api: "anthropic-messages",
    model: model({ api: "anthropic-messages" }),
    context: { messages: [sys("You are a mock."), user([text("hello")])] },
      },
  {
    name: "am-tools",
    api: "anthropic-messages",
    model: model({ api: "anthropic-messages" }),
    context: { messages: [sys("sys", [READ_TOOL]), user([text("use a tool")])] },
  },
  {
    name: "am-tool-flow",
    api: "anthropic-messages",
    model: model({ api: "anthropic-messages" }),
    context: { messages: [
      sys("sys", [READ_TOOL]),
      user([text("read it")]),
      assistant([{ type: "toolCall", id: "toolu_1", name: "read", arguments: { path: "a.txt" } }], { api: "anthropic-messages", stopReason: "toolUse" }),
      toolResult("toolu_1", "read", [text("file body")]),
    ] },
  },
  {
    name: "am-thinking",
    api: "anthropic-messages",
    model: model({ api: "anthropic-messages", reasoning: true }),
    context: { messages: [
      sys("sys"),
      user([text("think")]),
      assistant([{ type: "thinking", thinking: "hmm", thinkingSignature: "sig" }, text("done")], { api: "anthropic-messages", reasoning: true }),
      user([text("again")]),
    ] },
    options: { reasoning: "medium" },
  },
  {
    name: "am-cache-long",
    api: "anthropic-messages",
    model: model({ api: "anthropic-messages" }),
    context: { messages: [sys("sys"), user([text("one")]), assistant([text("two")]), user([text("three")])] },
    options: { cacheRetention: "long" },
  },

  // —— provider 兼容性分叉（A1）：非标准服务商不发 store、用 max_tokens、不用 developer 角色 ——
  {
    name: "oc-deepseek",
    api: "openai-completions",
    model: model({ provider: "deepseek", reasoning: true }),
    context: { messages: [sys("sys"), user([text("think")])] },
    options: { reasoning: "high" },
  },
  {
    name: "oc-deepseek-off",
    api: "openai-completions",
    model: model({ provider: "deepseek", reasoning: true }),
    context: { messages: [sys("sys"), user([text("hi")])] },
  },
  {
    name: "oc-opencode-go",
    api: "openai-completions",
    model: model({ provider: "opencode-go", baseUrl: "http://127.0.0.1:PORT/v1", reasoning: true }),
    context: { messages: [sys("sys"), user([text("think")])] },
    options: { reasoning: "medium" },
  },
  {
    name: "oc-zai",
    api: "openai-completions",
    model: model({ provider: "zai", reasoning: true }),
    context: { messages: [sys("sys"), user([text("think")])] },
    options: { reasoning: "high" },
  },
  {
    name: "oc-openrouter",
    api: "openai-completions",
    model: model({ provider: "openrouter", reasoning: true }),
    context: { messages: [sys("sys"), user([text("think")])] },
    options: { reasoning: "low" },
  },
];
