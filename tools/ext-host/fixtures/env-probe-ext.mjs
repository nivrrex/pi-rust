// `PI_SUBAGENT_PI_BIN` 注入探针：报出扩展进程看到的该环境变量。
export default function envProbe(pi) {
  pi.on("session_before_tree", () => ({
    summary: JSON.stringify({ piBin: process.env.PI_SUBAGENT_PI_BIN ?? null }),
  }));
}
