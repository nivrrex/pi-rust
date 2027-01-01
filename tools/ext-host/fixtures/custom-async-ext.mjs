// F478：ctx.ui.custom 组件在无按键的情况下异步调用 done()，宿主必须关闭面板。
import fs from "node:fs";

const logPath = process.env.PI_EXT_TEST_LOG;

function record(line) {
  if (!logPath) return;
  fs.appendFileSync(logPath, `${line}\n`);
}

class AsyncPanel {
  render() {
    return ["ASYNC-PANEL"];
  }
  handleInput() {}
  invalidate() {}
}

export default function asyncCustomExtension(pi) {
  pi.on("session_start", (_event, ctx) => {
    void ctx.ui
      .custom((_tui, _theme, _kb, done) => {
        setTimeout(() => {
          record("custom:async-done");
          done("auto");
        }, 250);
        return new AsyncPanel();
      })
      .then((value) => {
        record(`custom:async-result:${String(value)}`);
      });
  });
  pi.on("input", (event) => {
    record(`input:${String(event?.text ?? "")}`);
    return { action: "handled" };
  });
}
