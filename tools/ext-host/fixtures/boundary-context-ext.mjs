import fs from "node:fs";

export default function boundaryContextProbe(pi) {
  const info = {};
  const findModel = (event) => {
    const entries = event?.context?.contextEntries;
    if (!Array.isArray(entries)) return null;
    let model = null;
    for (const entry of entries) {
      const source = entry?.sourceEntry;
      if (source?.type === "model_change" && typeof source.modelId === "string") {
        model = source.modelId;
      }
    }
    return model;
  };
  pi.on("turn_end", (event) => {
    info.turn = {
      messageEntryId: event.messageEntryId,
      toolResultEntryIds: event.toolResultEntryIds,
      model: findModel(event),
      entries: event.context?.contextEntries?.length ?? -1,
      contextMessages: event.context?.contextMessages?.length ?? -1,
    };
    try {
      fs.writeFileSync(process.env.PI_BOUNDARY_LOG, JSON.stringify(info));
    } catch {}
  });
  pi.on("agent_before_settle", (event) => {
    info.settle = {
      model: findModel(event),
      entries: event.context?.contextEntries?.length ?? -1,
      llmMessages: event.context?.llmMessages?.length ?? -1,
      canContinue: event.context?.canContinue,
    };
    try {
      fs.writeFileSync(process.env.PI_BOUNDARY_LOG, JSON.stringify(info));
    } catch {}
  });
  pi.registerCommand("boundary-context-probe", {
    description: "report boundary context",
    handler: () => ({ text: JSON.stringify(info) }),
  });
}
