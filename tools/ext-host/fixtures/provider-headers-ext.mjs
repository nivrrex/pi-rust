// `before_provider_headers` 夹具：按上游契约原地修改事件 headers 对象。
export default function providerHeadersProbe(pi) {
  pi.on("before_provider_headers", (event) => {
    const headers = event?.headers ?? {};
    delete headers["x-drop-me"];
    if ("x-replace-me" in headers) headers["x-replace-me"] = "replaced";
    headers["x-injected"] = "from-extension";
  });
}
