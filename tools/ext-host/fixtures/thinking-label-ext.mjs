// 真实 `pi-ai-summary` 的最小替身：只在隐藏态给思考块一个 `+ Thought: …` 标签。
// 它验证的是流式路径也必须向扩展取标签，而不是只在回放/定稿时取。
//
// 必须改实例字段：宿主 shim 的构造函数会写 `this.hiddenThinkingLabel = undefined`，
// 只给原型加属性会被实例自有属性遮住。
import { AssistantMessageComponent } from "@earendil-works/pi-coding-agent";

export default function thinkingLabelExt(pi) {
  pi.on("session_start", () => {
    const proto = AssistantMessageComponent?.prototype;
    if (!proto || proto.__thinkingLabelFixture) return;
    proto.__thinkingLabelFixture = true;
    const original = proto.updateContent;
    proto.updateContent = function updateContent(message, ...args) {
      this.hiddenThinkingLabel = "+ Thought: 合成预览";
      return original.call(this, message, ...args);
    };
  });
}
