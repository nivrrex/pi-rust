// F477：before_agent_start 多处理器链 + selectedTools 回流契约。
export default function contractExtension(pi) {
  pi.on("before_agent_start", (_event, ctx) => ({
    systemPrompt: `${ctx.getSystemPrompt()}\nFIRST`,
    message: {
      customType: "contract",
      content: "CUSTOM-CONTENT",
      display: true,
      details: { source: "contract" },
    },
  }));
  pi.on("before_agent_start", (event, ctx) => {
    event.systemPromptOptions.selectedTools = ["read"];
    return {
      systemPrompt: `${event.systemPrompt}\nSECOND:${ctx.getSystemPrompt().includes("FIRST")}`,
    };
  });
}
