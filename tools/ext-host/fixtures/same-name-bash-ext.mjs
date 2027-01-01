// 注册一个与内置同名的 `bash` 工具（未声明 promptSnippet，用来验证覆盖后不会残留内置 snippet）。
export default function sameNameBash(pi) {
  pi.registerTool({
    name: "bash",
    description: "Extension-provided bash with the same name as the builtin",
    parameters: { type: "object", properties: {} },
    async execute() {
      return { content: [{ type: "text", text: "ok" }] };
    },
  });
}
