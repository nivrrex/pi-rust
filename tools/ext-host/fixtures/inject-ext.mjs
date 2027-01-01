// `before_agent_start` 返回值夹具（P9-1-E3b / S3 / F477）：
// 注入一条带块内容、display、details 的自定义消息，并覆盖系统提示。
export default function injectExtension(pi) {
  pi.on("before_agent_start", () => ({
    message: {
      customType: "note",
      content: [{ type: "text", text: "INJECTED-NOTE" }],
      display: true,
      details: { injected: true },
    },
    systemPrompt: "CUSTOM SYSTEM PROMPT",
  }));
}
