// F283：`message_end` 返回值替换消息（ref `agent-session.ts:1093-1099`）。
//
// ref 的 `emitMessageEnd` 把处理器返回的 `{message}` 经 `_replaceMessageInPlace`
// 原地替换，**之后**的落盘与后续判定都用替换后的消息。
// 真实使用方 `pi-agent-resilience` 靠它把网关通用 400 改写成 pi 认识的 overflow 文案。
export default function messageEndReplace(pi) {
  pi.on("message_end", (event) => {
    const message = event?.message;
    if (!message || message.role !== "assistant") return;
    const replacement = { ...message, content: message.content };
    // 只改正文里的哨兵文本，避免影响其它断言。
    replacement.content = (message.content ?? []).map((block) =>
      block?.type === "text" && typeof block.text === "string"
        ? { ...block, text: block.text.replace("ORIGINAL_TEXT", "REPLACED_TEXT") }
        : block,
    );
    replacement.errorMessage = "REPLACED_ERROR";
    return { message: replacement };
  });
}
