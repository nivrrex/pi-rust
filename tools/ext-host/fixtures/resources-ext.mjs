// `resources_discover` 夹具：把 PI_TEST_RESOURCES_DIR 作为扩展贡献的技能目录返回。
export default function (pi) {
  pi.on("resources_discover", (event) => {
    const dir = process.env.PI_TEST_RESOURCES_DIR;
    if (!dir) return;
    return { skillPaths: [dir] };
  });
}
