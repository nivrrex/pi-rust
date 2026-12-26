// `ctx.sessionManager.getEntries()` 缓存失效夹具：同一文件多次调用不重读；
// 文件追加后（mtime/size 变化）必须重新解析拿到新条目。
import fs from "node:fs";

export default function sessionManagerCacheExtension(pi) {
  pi.on("agent_end", (_event, ctx) => {
    const log = process.env.PI_EXT_TEST_LOG;
    if (!log) return;
    const first = ctx.sessionManager.getEntries();
    const second = ctx.sessionManager.getEntries();
    const rawA = ctx.sessionManager.fileEntries;
    const rawB = ctx.sessionManager.fileEntries;
    const file = ctx.sessionManager.getSessionFile();
    if (file) {
      fs.appendFileSync(file, "{\"type\":\"message\",\"id\":\"m3\"}\n");
    }
    const third = ctx.sessionManager.getEntries();
    const rawC = ctx.sessionManager.fileEntries;
    fs.appendFileSync(
      log,
      `cache:${first.length}:${second.length}:${third.length}:${Array.isArray(rawA)}:${rawA === rawB}:${Array.isArray(rawC)}:${rawC.length}\n`,
    );
  });
}
