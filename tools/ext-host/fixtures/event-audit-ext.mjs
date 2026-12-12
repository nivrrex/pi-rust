// 事件覆盖探针（只读用，不入产物）：把它注册到的每个事件名按到达顺序写进日志。
import fs from "node:fs";

const logPath = process.env.PI_TEST_EVENT_LOG;
const NAMES = [
  "session_start", "session_shutdown", "session_before_switch", "session_before_fork",
  "session_before_compact", "session_compact", "session_compact_failed", "session_before_tree",
  "session_tree", "session_info_changed",
  "context", "context_with_system", "before_provider_request", "before_provider_headers",
  "after_provider_response", "before_agent_start",
  "agent_start", "agent_end", "agent_before_settle", "agent_settled",
  "ui_prompt_start", "ui_prompt_end",
  "turn_start", "turn_end",
  "message_start", "message_update", "message_end",
  "tool_execution_start", "tool_execution_update", "tool_execution_end",
  "tool_call", "tool_result",
  "model_select", "thinking_level_select", "user_bash", "input",
  "project_trust", "resources_discover",
];

// 可选：让某个事件的 handler 慢一点（顺序用例用来证明"钩子与通知同一条队列"）。
const slowName = process.env.PI_TEST_SLOW_EVENT;
const slowMs = Number(process.env.PI_TEST_SLOW_EVENT_MS ?? 0);

export default function eventAudit(pi) {
  for (const name of NAMES) {
    pi.on(name, async () => {
      // 慢事件：**先睡再记**——这样日志行出现的时间就是"handler 完成"的时间，
      // 顺序用例据此判断后续事件是被排在同一条队列后面，还是被直连旁路超车。
      if (name === slowName && Number.isFinite(slowMs) && slowMs > 0) {
        await new Promise((resolve) => setTimeout(resolve, slowMs));
      }
      if (!logPath) return;
      try {
        fs.appendFileSync(logPath, `${name}\n`);
      } catch {
        /* ignore */
      }
    });
  }
}
