// 慢 handler 夹具（F337）：在 `message_start` 里睡眠，再把收到的事件名按顺序写进日志。
//
// 判据：pi-rs 对运行期事件**不设派发超时**（对齐 ref `runner.ts:988-1002` 的顺序
// `await handler(...)`），所以睡眠期间后续事件只会排队，不会丢。
import fs from "node:fs";

const logPath = process.env.PI_TEST_EVENT_LOG;
const sleepMs = Number(process.env.PI_TEST_SLOW_HANDLER_MS ?? 0);

function append(name) {
  if (!logPath) return;
  try {
    fs.appendFileSync(logPath, `${name}\n`);
  } catch {
    /* 日志写失败不影响判据里的 stderr 断言 */
  }
}

export default function slowHandlerExtension(pi) {
  for (const name of [
    "message_start",
    "message_end",
    "turn_start",
    "turn_end",
    "agent_start",
    "agent_end",
  ]) {
    pi.on(name, async () => {
      append(name);
      if (name === "message_start" && Number.isFinite(sleepMs) && sleepMs > 0) {
        await new Promise((resolve) => setTimeout(resolve, sleepMs));
      }
    });
  }
}
