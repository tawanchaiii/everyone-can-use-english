// Writes the JSON Schemas the Azure learning prompt embeds (`zodToJsonSchema(schema, { $refStrategy: "none" })`
// of LessonDraftSchema and MindmapGraphSchema, as src/main/learning/azure-text-generation.ts builds them).
// Usage: node scripts/learning-json-schemas.mjs
// Output: src-tauri/src/commands/learning/schemas/{lesson-draft,mindmap-graph}.json, read by azure.rs.
import { mkdtemp, mkdir, writeFile, rm } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { pathToFileURL } from "node:url";
import { build } from "esbuild";

const root = path.resolve(import.meta.dirname, "..");
const outDir = path.join(root, "src-tauri/src/commands/learning/schemas");
const tmp = await mkdtemp(path.join(os.tmpdir(), "learning-json-schemas-"));
try {
  const bundle = path.join(tmp, "subject.mjs");
  await build({
    stdin: {
      contents: `
        export { LessonDraftSchema, MindmapGraphSchema } from "./src/lib/learning-schemas.ts";
        export { zodToJsonSchema } from "zod-to-json-schema";
      `,
      resolveDir: root,
      loader: "ts",
    },
    bundle: true,
    format: "esm",
    platform: "node",
    outfile: bundle,
    logLevel: "error",
  });
  const { LessonDraftSchema, MindmapGraphSchema, zodToJsonSchema } = await import(pathToFileURL(bundle).href);
  await mkdir(outDir, { recursive: true });
  for (const [name, schema] of [["lesson-draft", LessonDraftSchema], ["mindmap-graph", MindmapGraphSchema]]) {
    await writeFile(path.join(outDir, `${name}.json`), JSON.stringify(zodToJsonSchema(schema, { $refStrategy: "none" })) + "\n");
  }
} finally {
  await rm(tmp, { recursive: true, force: true });
}
