// `session_before_tree` 夹具：**直接给出摘要**（上游契约 `{summary:{summary}}`）。
export default function beforeTreeSummary(pi) {
  pi.on("session_before_tree", () => ({ summary: { summary: "EXTENSION-SUMMARY" } }));
}
