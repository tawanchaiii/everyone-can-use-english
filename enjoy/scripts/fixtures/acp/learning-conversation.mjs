import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StreamableHTTPClientTransport } from "@modelcontextprotocol/sdk/client/streamableHttp.js";

// What the scripted agent does in a learning job, shared by fixture-agent.mjs (over ACP, for
// the Rust tests) and scripts/ipc-record.mjs (in process, for the Node recording): read the
// job context, then submit the payloads the script lists for the lesson topic or map title,
// in order, until one is accepted.
// script: { "<topic or title>": { "payloads": [...] } | { "wait": true } }
export async function learningConversation({ url, headers, script, signal, onTool }) {
  const transport = new StreamableHTTPClientTransport(new URL(url), { requestInit: { headers } });
  const client = new Client({ name: "enjoy-learning-fixture", version: "1.0.0" });
  await client.connect(transport);
  try {
    const call = async (name, args) => {
      await onTool?.(name);
      const result = await client.callTool({ name, arguments: args });
      return JSON.parse(result.content[0].text);
    };
    const context = await call("enjoy.get_job_context", {});
    const plan = script[context.brief?.topic ?? context.title] ?? { payloads: [] };
    if (plan.wait) {
      await new Promise((resolve) => {
        const timer = setTimeout(resolve, 30_000);
        signal?.addEventListener("abort", () => {
          clearTimeout(timer);
          resolve();
        }, { once: true });
      });
      return "cancelled";
    }
    const tool = context.kind === "text" ? "enjoy.submit_lesson_draft" : "enjoy.submit_mindmap";
    for (const payload of plan.payloads) {
      const answer = await call(tool, {
        schemaVersion: 1,
        jobId: context.jobId,
        stageId: context.stageId,
        attemptId: context.attemptId,
        expectedRevisionId: context.revisionId,
        payload,
      });
      if (answer.accepted === true) return "accepted";
    }
    return "rejected";
  } finally {
    await client.close();
  }
}
