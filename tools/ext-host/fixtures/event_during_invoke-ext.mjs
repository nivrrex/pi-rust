// F270：长工具调用期间普通事件必须仍能送达（不占满 actor）。
// 工具 `ext_wait` 等 1.2s；期间发 `message_end`，扩展记录到全局。
let sawMessageEnd = false;
let sawToolResult = false;
export default function eventDuringInvoke(pi) {
  pi.on("message_end", () => {
    sawMessageEnd = true;
  });
  // 有返回值事件：长工具期间必须并发送达，并且返回值要能带回去。
  pi.on("tool_result", () => {
    sawToolResult = true;
    return { content: [{ type: "text", text: "rewritten-by-event" }] };
  });
  pi.registerTool({
    name: "ext_saw_message_end",
    description: "报告 message_end 与 tool_result 是否在长工具期间收到",
    parameters: { type: "object", properties: {} },
    async execute() {
      return { content: [{ type: "text", text: `saw:${sawMessageEnd}:${sawToolResult}` }] };
    },
  });
  pi.registerTool({
    name: "ext_wait",
    description: "等 2s",
    parameters: { type: "object", properties: {} },
    async execute() {
      await new Promise((resolve) => setTimeout(resolve, 2000));
      return { content: [{ type: "text", text: "waited" }] };
    },
  });
}
