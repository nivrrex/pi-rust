// F276：扩展 `ctx.reload()` 探针。
//
// ref `extensions/types.ts:392` 的 `reload()` 与 `/reload` 命令走同一条
// `handleReloadCommand`（`interactive-mode.ts:1965` 的 `reload: async () => …`）。
// 改前 runner 里只是 `noteNotImplemented("ctx.reload")` 的空操作：
// 扩展调它宿主什么都不做，也没有任何可见反馈。
//
// 本探针在 `session_start` 里调一次 `ctx.reload()`，把返回值写进标记文件。
import { writeFileSync } from "node:fs";

export default function reloadProbe(pi) {
  pi.on("session_start", async (event, ctx) => {
    const marker = process.env.RELOAD_MARKER;
    if (!marker) return;
    if (event.reason !== "startup") return;
    let outcome = "unset";
    try {
      await ctx.reload();
      outcome = "ok";
    } catch (error) {
      outcome = `error:${error?.message ?? error}`;
    }
    try {
      writeFileSync(marker, outcome);
    } catch {
      // 标记文件写不了就算了（不影响被测行为）。
    }
  });
}
