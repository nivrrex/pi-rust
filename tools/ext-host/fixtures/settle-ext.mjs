// `agent_before_settle` 的"再跑一轮"夹具（P9-1-E3b / S3）：
// 第一次 settle 时返回 `continue: true`，第二次返回 false ⇒ 恰好两轮。
// `PI_TEST_SETTLE_DELAY_MS` 只供慢处理器回归用例使用；不设置时保持原来的快速路径。
const delayMs = Number(process.env.PI_TEST_SETTLE_DELAY_MS ?? 0);
const settleDelayMs = Number.isFinite(delayMs) && delayMs > 0 ? delayMs : 0;
let rounds = 0;

export default function settleExtension(pi) {
  pi.on("agent_before_settle", async () => {
    rounds += 1;
    if (rounds === 1 && settleDelayMs > 0) {
      await new Promise((resolve) => setTimeout(resolve, settleDelayMs));
    }
    if (rounds > 1) return { continue: false };
    return {
      entries: [
        {
          type: "custom_message",
          customType: "test-continuation",
          content: "continue now",
          display: false,
        },
      ],
      continue: true,
    };
  });
}
