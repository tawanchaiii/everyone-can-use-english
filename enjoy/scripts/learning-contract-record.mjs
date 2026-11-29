// Records what the REAL TypeScript learning contract returns, for the Rust port to match
// (src-tauri/src/commands/learning/{contract,grading}.rs read the output in `cargo test`).
// Usage: node scripts/learning-contract-record.mjs
// Output: rust/app-cases/learning-contract/cases.jsonl, one {"fn","args","result"} per line.
//
// Bundles learning-schemas, learning-validator, cefr-rubrics and practice-grading with esbuild, builds a corpus of
// realistic lessons, maps and exercises plus mutations that reach every issue code, warning code, grading branch and
// the JavaScript text traps (UTF-16 lengths, \s and trim sets, NFKC, lookbehind boundaries), and runs it.
//
// Reduction: zod's own schema messages and sub-paths are not reproduced by the port, so every `schema_invalid` issue
// becomes one issue per failing part with path ["brief" | "draft" | "graph"] and a fixed message.
//
// A case may carry `raw: [from, to]`; the pair rewrites the first `from` in the JSON line (JSON.stringify cannot write
// `2.0`, which z.number().int() accepts).
import { mkdtemp, mkdir, writeFile, rm } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { pathToFileURL } from "node:url";
import { build } from "esbuild";

const root = path.resolve(import.meta.dirname, "..");
const outFile = path.join(root, "rust/app-cases/learning-contract/cases.jsonl");
const SCHEMA_MESSAGE = "does not match the learning contract schema";

const tmp = await mkdtemp(path.join(os.tmpdir(), "learning-contract-record-"));
let ts;
try {
  const bundle = path.join(tmp, "subject.mjs");
  await build({
    stdin: {
      contents: `
        export * from "./src/lib/learning-schemas.ts";
        export * from "./src/lib/learning-validator.ts";
        export * from "./src/lib/cefr-rubrics.ts";
        export * from "./src/lib/practice-grading.ts";
      `,
      resolveDir: root,
      loader: "ts",
    },
    bundle: true,
    platform: "node",
    format: "esm",
    outfile: bundle,
    logLevel: "error",
    tsconfig: path.join(root, "tsconfig.json"),
  });
  ts = await import(pathToFileURL(bundle).href);
} finally {
  await rm(tmp, { recursive: true, force: true });
}

// ---------------------------------------------------------------------------------------------------------------
// Recording
// ---------------------------------------------------------------------------------------------------------------
const clone = (value) => (value === undefined ? undefined : JSON.parse(JSON.stringify(value)));
const reduceIssues = (issues) => {
  const out = [];
  const seen = new Set();
  for (const item of issues) {
    if (item.code !== "schema_invalid") { out.push(item); continue; }
    const part = item.path[0];
    if (seen.has(part)) continue;
    seen.add(part);
    out.push({ code: "schema_invalid", path: [part], message: SCHEMA_MESSAGE });
  }
  return out;
};
const passes = (schema) => (value) => schema.safeParse(value).success;
const subjects = {
  is_content_id: passes(ts.ContentIdSchema),
  is_resource_id: passes(ts.ServiceResourceIdSchema),
  is_cefr_level: passes(ts.CefrLevelSchema),
  lesson_brief: passes(ts.LessonBriefSchema),
  map_brief: passes(ts.MapBriefSchema),
  lesson_draft: passes(ts.LessonDraftSchema),
  mindmap_graph: passes(ts.MindmapGraphSchema),
  exercise: passes(ts.ExerciseSchema),
  validate_lesson_draft: (draft, brief) => reduceIssues(ts.validateLessonDraft(draft, brief).issues),
  validate_mindmap_graph: (graph) => reduceIssues(ts.validateMindmapGraph(graph).issues),
  evaluate_lesson_draft: (draft, brief) => {
    const result = ts.evaluateLessonDraft(draft, brief);
    return { ok: result.ok, issues: reduceIssues(result.issues), warnings: result.warnings };
  },
  grade_practice: (exercise, answer) => {
    try {
      return { ok: true, grade: ts.gradePractice(exercise, answer) };
    } catch (error) {
      if (error instanceof ts.PracticeGradingError) return { ok: false, code: error.code };
      throw error;
    }
  },
};

const cases = [];
const seenKeys = new Set();
function record(fn, args, raw) {
  const wire = clone(args);
  const key = JSON.stringify([fn, wire, raw ?? null]);
  if (seenKeys.has(key)) return;
  seenKeys.add(key);
  const result = clone(subjects[fn](...wire));
  let line = JSON.stringify({ fn, args: wire, result });
  if (raw) {
    if (!line.includes(raw[0])) throw new Error(`raw rewrite not found: ${raw[0]}`);
    line = line.replace(raw[0], raw[1]);
  }
  cases.push(line);
}

// ---------------------------------------------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------------------------------------------
const target = (id, term, extra = {}) => ({
  id,
  term,
  sense: `sense of ${term}`,
  definition: `Definition of ${term}.`,
  translationVi: "nghĩa của từ",
  example: `An example with ${term}.`,
  ...extra,
});
const exercisesFor = (t) => [
  {
    kind: "meaning", id: `m-${t.id}`, prompt: `What does ${t.term} mean?`, targetIds: [t.id],
    choices: [{ id: "c-1", text: t.definition }, { id: "c-2", text: "Something else" }], answerChoiceIds: ["c-1"],
  },
  { kind: "fill", id: `f-${t.id}`, prompt: `Use it: ${t.term}`, targetIds: [t.id], acceptedAnswers: [t.term] },
  {
    kind: "order", id: `o-${t.id}`, prompt: `Order the words: ${t.term}`, targetIds: [t.id],
    tokens: [{ id: "k-1", text: "I" }, { id: "k-2", text: t.term }], acceptedOrders: [["k-1", "k-2"]],
  },
  { kind: "retell", id: `r-${t.id}`, prompt: "Retell it.", targetIds: [t.id], hints: ["Say it again."] },
];
// A lesson that passes every check except the CEFR length warning; options reshape it.
function lesson({ targets = [target("t-coffee", "coffee")], text, level = "A2", length = "short", imageCount = 1, keywords, topic = "A cafe" } = {}) {
  const story = text ?? `Today I use ${targets.map((t) => t.term).join(" and ")} at home.`;
  const brief = { topic, ...(keywords ? { keywords } : {}), level, length, imageCount, audio: false, targets };
  const draft = {
    title: "A day",
    sections: [{ id: "s-1", text: story, targetIds: targets.map((t) => t.id) }],
    glossary: targets.map((t) => ({ targetId: t.id, definition: t.definition, translationVi: t.translationVi, example: t.example })),
    scenes: Array.from({ length: imageCount }, (_, i) => ({
      id: `sc-${i + 1}`, description: "A quiet room.", sectionIds: ["s-1"], targetIds: targets.map((t) => t.id),
    })),
    exercises: targets.flatMap(exercisesFor),
    entityDescriptions: [],
  };
  return { draft, brief };
}
const twoTargets = () => lesson({
  targets: [target("t-coffee", "coffee"), target("t-colleague", "colleague")],
  text: "Mara orders coffee with a colleague at the cafe.",
});
// Two targets need exercises with distinct choice/token ids per exercise, which exercisesFor already gives
// (ids are scoped per exercise), so only exercise ids differ.

const recordLesson = (draft, brief, { schema = true } = {}) => {
  if (schema) {
    record("lesson_draft", [draft]);
    record("lesson_brief", [brief]);
  }
  record("validate_lesson_draft", [draft, brief]);
  record("evaluate_lesson_draft", [draft, brief]);
};
const mutate = (base, edit) => {
  const copy = clone(base);
  edit(copy.draft, copy.brief);
  return copy;
};
const words = (n, sentenceLength = 1000) => {
  const pool = ["Mara", "orders", "coffee", "and", "I", "walk", "to", "the", "cafe", "with", "my", "friend"];
  return Array.from({ length: n }, (_, i) => `${pool[i % pool.length]}${(i + 1) % sentenceLength === 0 || i === n - 1 ? "." : ""}`).join(" ");
};
const repeat = (value, n) => value.repeat(n);

// ---------------------------------------------------------------------------------------------------------------
// Atoms: ids, uuids, levels, map briefs
// ---------------------------------------------------------------------------------------------------------------
for (const value of [
  "a", "A1", "a.b-c_d", "9", "a".repeat(64), "a".repeat(65), "", ".a", "-a", "_a", "a b", "a\n", "\na", "é", "０", "a\u0000",
  "a/b", "a:b", "ａ", "a\u{1F600}", "target-order", "T", "a-", "a.", "a_", "0", "~a",
  null, 5, true, [], {}, ["a"], { id: "a" },
]) record("is_content_id", [value]);
for (const value of [
  "5d6f1c2a-7d5b-4f83-b2c1-0e65a2a48e21", "5D6F1C2A-7D5B-4F83-B2C1-0E65A2A48E21", "00000000-0000-0000-0000-000000000000",
  "ffffffff-ffff-ffff-ffff-ffffffffffff", "5d6f1c2a7d5b4f83b2c10e65a2a48e21", "5d6f1c2a-7d5b-4f83-b2c1-0e65a2a48e2",
  "5d6f1c2a-7d5b-4f83-b2c1-0e65a2a48e211", "5d6f1c2a-7d5b-4f83-b2c1-0e65a2a48e21\n", " 5d6f1c2a-7d5b-4f83-b2c1-0e65a2a48e21",
  "{5d6f1c2a-7d5b-4f83-b2c1-0e65a2a48e21}", "urn:uuid:5d6f1c2a-7d5b-4f83-b2c1-0e65a2a48e21", "5d6f1c2a-7d5b-4f83-b2c1-0e65a2a48e2g",
  "5d6f1c2a-7d5b-4f83-b2c1-0e65a2a48e2１", "5d6f1c2a_7d5b_4f83_b2c1_0e65a2a48e21", "5d6f1c2-a7d5b-4f83-b2c1-0e65a2a48e21", "",
  "5d6f1c2a-7d5b-1f83-b2c1-0e65a2a48e21", "5d6f1c2a-7d5b-0f83-f2c1-0e65a2a48e21", null, 5, [],
]) record("is_resource_id", [value]);
for (const value of ["A1", "A2", "B1", "B2", "C1", "C2", "a1", "A3", "C3", "", " A1", "A1 ", "B", null, 1, ["A1"]]) record("is_cefr_level", [value]);
for (const value of [
  { level: "A1", illustrations: true }, { level: "C2", illustrations: false }, { level: "A1" }, { illustrations: true },
  { level: "A1", illustrations: "true" }, { level: "A1", illustrations: null }, { level: "A1", illustrations: true, extra: 1 },
  { level: "Z9", illustrations: true }, {}, null, [], "A1", 5, { level: "A1", illustrations: 1 }, { level: null, illustrations: true },
]) record("map_brief", [value]);

// ---------------------------------------------------------------------------------------------------------------
// Lesson: schema and structural mutations (each recorded as schema booleans, validate and evaluate)
// ---------------------------------------------------------------------------------------------------------------
const base = twoTargets();
const lessonMutations = {
  "base": () => {},
  // brief schema
  "brief no topic": (d, b) => { delete b.topic; },
  "brief topic null": (d, b) => { b.topic = null; },
  "brief topic 500": (d, b) => { b.topic = "x".repeat(500); },
  "brief topic 501": (d, b) => { b.topic = "x".repeat(501); },
  "brief topic astral 251": (d, b) => { b.topic = "\u{1F600}".repeat(251); },
  "brief topic astral 250": (d, b) => { b.topic = "\u{1F600}".repeat(250); },
  "brief topic number": (d, b) => { b.topic = 5; },
  "brief keywords ok": (d, b) => { b.keywords = ["coffee", "colleague"]; },
  "brief keywords 12": (d, b) => { b.keywords = Array.from({ length: 12 }, (_, i) => `k${i}`); },
  "brief keywords 13": (d, b) => { b.keywords = Array.from({ length: 13 }, (_, i) => `k${i}`); },
  "brief keyword 81": (d, b) => { b.keywords = ["x".repeat(81)]; },
  "brief keyword 80": (d, b) => { b.keywords = ["x".repeat(80)]; },
  "brief keyword blank": (d, b) => { b.keywords = ["   "]; },
  "brief keyword feff blank": (d, b) => { b.keywords = ["﻿"]; },
  "brief keyword nel only": (d, b) => { b.keywords = ["\u0085"]; },
  "brief keyword null": (d, b) => { b.keywords = null; },
  "brief keywords duplicate": (d, b) => { b.keywords = ["Coffee", "tea", " coffee "]; },
  "brief keywords duplicate nbsp feff": (d, b) => { b.keywords = ["ice cream", "ice cream", "ICE﻿CREAM"]; },
  "brief keywords duplicate nfkc": (d, b) => { b.keywords = ["coffee", "ｃｏｆｆｅｅ"]; },
  "brief keywords duplicate quote": (d, b) => { b.keywords = ["don't", "don’t", "donʼt", "don‛t", "don＇t"]; },
  "brief level A3": (d, b) => { b.level = "A3"; },
  "brief level lowercase": (d, b) => { b.level = "a2"; },
  "brief level missing": (d, b) => { delete b.level; },
  "brief length huge": (d, b) => { b.length = "huge"; },
  "brief length missing": (d, b) => { delete b.length; },
  "brief imageCount 0 scene": (d, b) => { b.imageCount = 0; },
  "brief imageCount 0 no scene": (d, b) => { b.imageCount = 0; d.scenes = []; },
  "brief imageCount 2": (d, b) => { b.imageCount = 2; },
  "brief imageCount 4": (d, b) => { b.imageCount = 4; },
  "brief imageCount 5": (d, b) => { b.imageCount = 5; },
  "brief imageCount -1": (d, b) => { b.imageCount = -1; },
  "brief imageCount 1.5": (d, b) => { b.imageCount = 1.5; },
  "brief imageCount string": (d, b) => { b.imageCount = "1"; },
  "brief imageCount null": (d, b) => { b.imageCount = null; },
  "brief imageCount missing": (d, b) => { delete b.imageCount; },
  "brief audio string": (d, b) => { b.audio = "yes"; },
  "brief audio true": (d, b) => { b.audio = true; },
  "brief audio missing": (d, b) => { delete b.audio; },
  "brief targets empty": (d, b) => { b.targets = []; },
  "brief targets 13": (d, b) => { b.targets = Array.from({ length: 13 }, (_, i) => target(`t-${i}`, `word${i}`)); },
  "brief targets 12": (d, b) => { b.targets = Array.from({ length: 12 }, (_, i) => target(`t-${i}`, `word${i}`)); },
  "brief targets not array": (d, b) => { b.targets = {}; },
  "brief unknown key": (d, b) => { b.extra = 1; },
  "brief target missing sense": (d, b) => { delete b.targets[0].sense; },
  "brief target term 81": (d, b) => { b.targets[0].term = "x".repeat(81); },
  "brief target term blank": (d, b) => { b.targets[0].term = " 　 "; },
  "brief target sense 501": (d, b) => { b.targets[0].sense = "x".repeat(501); },
  "brief target definition 601": (d, b) => { b.targets[0].definition = "x".repeat(601); },
  "brief target translation 601": (d, b) => { b.targets[0].translationVi = "x".repeat(601); },
  "brief target example 601": (d, b) => { b.targets[0].example = "x".repeat(601); },
  "brief target example blank": (d, b) => { b.targets[0].example = ""; },
  "brief target extra key": (d, b) => { b.targets[0].score = 1; },
  "brief target id leading dash": (d, b) => { b.targets[0].id = "-x"; },
  "brief target id 65": (d, b) => { b.targets[0].id = "a".repeat(65); },
  "brief target id space": (d, b) => { b.targets[0].id = "a b"; },
  "brief target id accent": (d, b) => { b.targets[0].id = "é"; },
  "brief target inflections 12": (d, b) => { b.targets[0].inflections = Array.from({ length: 12 }, (_, i) => `coffee${i}`); },
  "brief target inflections 13": (d, b) => { b.targets[0].inflections = Array.from({ length: 13 }, (_, i) => `coffee${i}`); },
  "brief target inflections null": (d, b) => { b.targets[0].inflections = null; },
  "brief target inflection blank": (d, b) => { b.targets[0].inflections = [" "]; },
  "brief target evidence ok": (d, b) => { b.targets[0].evidence = { status: "dictionary", source: "local-en-vi" }; },
  "brief target evidence status": (d, b) => { b.targets[0].evidence = { status: "maybe" }; },
  "brief target evidence source blank": (d, b) => { b.targets[0].evidence = { status: "user", source: "" }; },
  "brief target evidence source 301": (d, b) => { b.targets[0].evidence = { status: "user", source: "x".repeat(301) }; },
  "brief target evidence null": (d, b) => { b.targets[0].evidence = null; },
  "brief target evidence extra": (d, b) => { b.targets[0].evidence = { status: "user", note: 1 }; },
  // draft schema
  "draft title blank": (d) => { d.title = "  "; },
  "draft title 200": (d) => { d.title = "t".repeat(200); },
  "draft title 201": (d) => { d.title = "t".repeat(201); },
  "draft title number": (d) => { d.title = 1; },
  "draft sections empty": (d) => { d.sections = []; },
  "draft sections 13": (d) => { d.sections = Array.from({ length: 13 }, (_, i) => ({ id: `s-${i}`, text: "coffee colleague", targetIds: [] })); },
  "draft section text blank": (d) => { d.sections[0].text = "\n\t "; },
  "draft section text 24000": (d) => { d.sections[0].text = `Mara orders coffee with a colleague. ${"a".repeat(23_000)}`; },
  "draft section text 24001": (d) => { d.sections[0].text = `Mara orders coffee with a colleague. ${"a".repeat(24_000)}`; },
  "draft section 1200 words": (d) => { d.sections[0].text = `coffee colleague ${words(1_198)}`; },
  "draft section 1201 words": (d) => { d.sections[0].text = `coffee colleague ${words(1_199)}`; },
  "draft section 1201 words feff": (d) => { d.sections[0].text = `coffee﻿colleague ${words(1_199).replaceAll(" ", "﻿")}`; },
  "draft section 1200 words nel": (d) => { d.sections[0].text = `coffee colleague ${words(1_199).replaceAll(" ", "\u0085")}`; },
  "draft sections total 1201 words": (d) => {
    d.sections = [
      { id: "s-1", text: `coffee colleague ${words(598)}`, targetIds: ["t-coffee", "t-colleague"] },
      { id: "s-2", text: words(601), targetIds: [] },
    ];
  },
  "draft sections total 1200 words": (d) => {
    d.sections = [
      { id: "s-1", text: `coffee colleague ${words(598)}`, targetIds: ["t-coffee", "t-colleague"] },
      { id: "s-2", text: words(600), targetIds: [] },
    ];
  },
  "draft section targetIds 13": (d) => { d.sections[0].targetIds = Array.from({ length: 13 }, (_, i) => `x-${i}`); },
  "draft section extra key": (d) => { d.sections[0].note = 1; },
  "draft section missing targetIds": (d) => { delete d.sections[0].targetIds; },
  "draft section id bad": (d) => { d.sections[0].id = "bad id"; },
  "draft glossary empty": (d) => { d.glossary = []; },
  "draft glossary 13": (d) => { d.glossary = Array.from({ length: 13 }, () => clone(d.glossary[0])); },
  "draft glossary definition 601": (d) => { d.glossary[0].definition = "x".repeat(601); },
  "draft glossary extra key": (d) => { d.glossary[0].note = 1; },
  "draft scenes 5": (d, b) => { b.imageCount = 4; d.scenes = Array.from({ length: 5 }, (_, i) => ({ id: `sc-${i}`, description: "A room.", sectionIds: ["s-1"], targetIds: [] })); },
  "draft scenes 4": (d, b) => { b.imageCount = 4; d.scenes = Array.from({ length: 4 }, (_, i) => ({ id: `sc-${i}`, description: "A room.", sectionIds: ["s-1"], targetIds: [] })); },
  "draft scene description blank": (d) => { d.scenes[0].description = " "; },
  "draft scene sectionIds 13": (d) => { d.scenes[0].sectionIds = Array.from({ length: 13 }, (_, i) => `x-${i}`); },
  "draft scene entityDescriptionIds 24": (d) => { d.scenes[0].entityDescriptionIds = Array.from({ length: 24 }, (_, i) => `x-${i}`); },
  "draft scene entityDescriptionIds 25": (d) => { d.scenes[0].entityDescriptionIds = Array.from({ length: 25 }, (_, i) => `x-${i}`); },
  "draft scene entityDescriptionIds null": (d) => { d.scenes[0].entityDescriptionIds = null; },
  "draft scene extra key": (d) => { d.scenes[0].note = 1; },
  "draft exercises 48": (d) => {
    d.exercises = Array.from({ length: 48 }, (_, i) => ({ kind: "retell", id: `r-${i}`, prompt: "Retell it.", targetIds: ["t-coffee"] }));
  },
  "draft exercises 49": (d) => {
    d.exercises = Array.from({ length: 49 }, (_, i) => ({ kind: "retell", id: `r-${i}`, prompt: "Retell it.", targetIds: ["t-coffee"] }));
  },
  "draft exercises none": (d) => { d.exercises = []; },
  "draft exercise bad kind": (d) => { d.exercises[0].kind = "listen"; },
  "draft exercise extra key": (d) => { d.exercises[3].score = 1; },
  "draft entityDescriptions 24": (d) => {
    d.entityDescriptions = Array.from({ length: 24 }, (_, i) => ({ id: `e-${i}`, description: "A cafe." }));
  },
  "draft entityDescriptions 25": (d) => {
    d.entityDescriptions = Array.from({ length: 25 }, (_, i) => ({ id: `e-${i}`, description: "A cafe." }));
  },
  "draft entity uuid": (d) => { d.entityDescriptions = [{ id: "e-1", description: "A cafe.", entityResourceId: "5d6f1c2a-7d5b-4f83-b2c1-0e65a2a48e21" }]; },
  "draft entity uuid upper": (d) => { d.entityDescriptions = [{ id: "e-1", description: "A cafe.", entityResourceId: "5D6F1C2A-7D5B-4F83-B2C1-0E65A2A48E21" }]; },
  "draft entity uuid bad": (d) => { d.entityDescriptions = [{ id: "e-1", description: "A cafe.", entityResourceId: "not-a-uuid" }]; },
  "draft entity uuid null": (d) => { d.entityDescriptions = [{ id: "e-1", description: "A cafe.", entityResourceId: null }]; },
  "draft entity description blank": (d) => { d.entityDescriptions = [{ id: "e-1", description: "" }]; },
  "draft unknown key": (d) => { d.extra = 1; },
  "draft missing glossary": (d) => { delete d.glossary; },
  "draft scenes null": (d) => { d.scenes = null; },
  // structural issues
  "scene count exceeds": (d, b) => { b.imageCount = 0; },
  "scene count mismatch fewer": (d, b) => { b.imageCount = 2; },
  "scene count mismatch none": (d) => { d.scenes = []; },
  "duplicate target ids": (d, b) => { b.targets[1].id = "t-coffee"; },
  "duplicate section ids": (d) => { d.sections.push({ ...clone(d.sections[0]) }); },
  "duplicate scene ids": (d, b) => { b.imageCount = 2; d.scenes.push(clone(d.scenes[0])); },
  "duplicate exercise ids": (d) => { d.exercises[1].id = d.exercises[0].id; },
  "duplicate entity ids": (d) => {
    d.entityDescriptions = [{ id: "e-1", description: "A cafe." }, { id: "e-1", description: "A park." }];
  },
  "duplicate section targetIds": (d) => { d.sections[0].targetIds = ["t-coffee", "t-coffee", "t-colleague"]; },
  "duplicate scene targetIds": (d) => { d.scenes[0].targetIds = ["t-coffee", "t-coffee"]; },
  "duplicate scene sectionIds": (d) => { d.scenes[0].sectionIds = ["s-1", "s-1"]; },
  "duplicate scene entityIds": (d) => {
    d.entityDescriptions = [{ id: "e-1", description: "A cafe." }];
    d.scenes[0].entityDescriptionIds = ["e-1", "e-1"];
  },
  "scene entity ok": (d) => {
    d.entityDescriptions = [{ id: "e-1", description: "A cafe." }];
    d.scenes[0].entityDescriptionIds = ["e-1"];
  },
  "duplicate exercise targetIds": (d) => { d.exercises[3].targetIds = ["t-coffee", "t-coffee"]; },
  "dangling scene section": (d) => { d.scenes[0].sectionIds = ["s-9"]; },
  "dangling scene entity": (d) => { d.scenes[0].entityDescriptionIds = ["e-9"]; },
  "section target out of scope": (d) => { d.sections[0].targetIds.push("t-other"); },
  "scene target out of scope": (d) => { d.scenes[0].targetIds = ["t-other"]; },
  "glossary target out of scope": (d) => { d.glossary[0].targetId = "t-other"; },
  "exercise target out of scope": (d) => { d.exercises[3].targetIds = ["t-other"]; },
  "target missing from sections": (d) => { d.sections[0].targetIds = ["t-coffee"]; },
  "target missing glossary": (d) => { d.glossary.pop(); },
  "target double glossary": (d) => { d.glossary.push(clone(d.glossary[0])); },
  "everything wrong": (d, b) => {
    b.imageCount = 0; b.targets[1].id = "t-coffee"; d.sections[0].targetIds = ["t-coffee", "t-coffee", "t-x"];
    d.scenes[0].sectionIds = ["s-9", "s-9"]; d.glossary = [d.glossary[0], d.glossary[0]]; d.exercises[0].targetIds = ["t-y"];
  },
  // evaluator content issues
  "inflections valid": (d, b) => { b.targets[0].inflections = ["coffees"]; },
  "inflections invalid": (d, b) => { b.targets[0].inflections = ["coffees", "coffeed", "xyz", "coffee's"]; },
  "inflections repeated invalid": (d, b) => { b.targets[0].inflections = ["xyz", "xyz", "coffees"]; },
  "inflections second target": (d, b) => { b.targets[1].inflections = ["colleagues", "colleague's", "colleagues'", "colleagued"]; },
  "inflection case": (d, b) => { b.targets[0].inflections = ["COFFEES", "Coffee"]; },
  "inflection nfkc": (d, b) => { b.targets[0].inflections = ["ｃｏｆｆｅｅｓ"]; },
  "duplicate target by identity": (d, b) => { b.targets.push({ ...target("t-dup", "Coffee"), sense: "SENSE  of coffee" }); d.glossary.push({ ...d.glossary[0], targetId: "t-dup" }); d.sections[0].targetIds.push("t-dup"); },
  "duplicate target identity nbsp": (d, b) => {
    b.targets[1] = { ...target("t-colleague", "coffee"), sense: "sense of﻿coffee" };
  },
  "meaning two targets": (d) => { d.exercises[0].targetIds = ["t-coffee", "t-colleague"]; },
  "meaning prompt lacks term": (d) => {
    d.exercises[0].prompt = "What does it mean?"; d.exercises[0].choices = [{ id: "c-1", text: "A drink" }, { id: "c-2", text: "A person" }];
  },
  "meaning term only in choice": (d) => {
    d.exercises[0].prompt = "Pick one."; d.exercises[0].choices = [{ id: "c-1", text: "Hot coffee." }, { id: "c-2", text: "A person" }];
  },
  "fill answer carries term": (d) => { d.exercises[1].prompt = "Type it."; d.exercises[1].acceptedAnswers = ["coffee"]; },
  "fill lacks term": (d) => { d.exercises[1].prompt = "Type it."; d.exercises[1].acceptedAnswers = ["tea"]; },
  "order lacks term": (d) => { d.exercises[2].prompt = "Order."; d.exercises[2].tokens[1].text = "tea"; },
  "retell claims many": (d) => { d.exercises[3].targetIds = ["t-coffee", "t-colleague"]; },
  "no exercises": (d) => { d.exercises = []; },
  "only meaning": (d) => { d.exercises = [d.exercises[0]]; },
  "no meaning": (d) => { d.exercises.splice(0, 1); d.exercises.splice(3, 1); },
  "no fill": (d) => { d.exercises = d.exercises.filter((e) => e.kind !== "fill"); },
  "no order": (d) => { d.exercises = d.exercises.filter((e) => e.kind !== "order"); },
  "no retell": (d) => { d.exercises = d.exercises.filter((e) => e.kind !== "retell"); },
  "target exposure one": (d) => { d.exercises = d.exercises.filter((e) => e.id !== "r-t-coffee"); },
  "ambiguous meaning choices": (d) => { d.exercises[0].choices = [{ id: "c-1", text: "Coffee drink" }, { id: "c-2", text: "COFFEE  drink" }]; },
  "ambiguous meaning choices three": (d) => {
    d.exercises[0].choices = [{ id: "c-1", text: "a b" }, { id: "c-2", text: "A  B" }, { id: "c-3", text: "a b" }];
  },
  "ambiguous fill answers": (d) => { d.exercises[1].acceptedAnswers = ["coffee", "Coffee", "COFFEE "]; },
  "ambiguous fill nfkc": (d) => { d.exercises[1].acceptedAnswers = ["coffee", "ｃｏｆｆｅｅ", "cofﬁ"]; },
  "target story missing": (d) => { d.sections[0].text = "Mara orders tea with a friend."; },
  "section target missing": (d) => {
    d.sections.push({ id: "s-2", text: "Mara orders tea.", targetIds: ["t-coffee"] });
  },
  "section target other": (d) => {
    d.sections.push({ id: "s-2", text: "Mara orders coffee.", targetIds: ["t-colleague"] });
  },
  "keywords topic blank": (d, b) => { b.topic = ""; b.keywords = []; },
};
for (const [, edit] of Object.entries(lessonMutations)) {
  const { draft, brief } = mutate(base, edit);
  recordLesson(draft, brief);
}
// Inputs that are not objects at all.
for (const bad of [null, [], "text", 5, true, {}]) {
  recordLesson(bad, base.brief);
  recordLesson(base.draft, bad);
  recordLesson(bad, bad, { schema: false });
}
// 2.0 is an integer to zod (and to JSON.parse), so the port must accept the float spelling too.
{
  const { draft, brief } = base;
  for (const [from, to] of [['"imageCount":1', '"imageCount":1.0']]) {
    record("lesson_brief", [brief], [from, to]);
    record("validate_lesson_draft", [draft, brief], [from, to]);
    record("evaluate_lesson_draft", [draft, brief], [from, to]);
  }
  const zero = mutate(base, (d, b) => { b.imageCount = 0; d.scenes = []; });
  record("lesson_brief", [zero.brief], ['"imageCount":0', '"imageCount":0.0']);
  record("evaluate_lesson_draft", [zero.draft, zero.brief], ['"imageCount":0', '"imageCount":0.0']);
  const four = mutate(base, (d, b) => { b.imageCount = 4; });
  record("lesson_brief", [four.brief], ['"imageCount":4', '"imageCount":4.0']);
  record("lesson_brief", [four.brief], ['"imageCount":4', '"imageCount":4e0']);
}

// ---------------------------------------------------------------------------------------------------------------
// Whole-term matching: boundaries, normalization, variants, alternation order
// ---------------------------------------------------------------------------------------------------------------
const termCases = [
  ["coffee", [], "I like coffee."], ["coffee", [], "I like COFFEE."], ["Coffee", [], "I like coffee."],
  ["coffee", [], "I like coffees."], ["coffee", ["coffees"], "I like coffees."], ["coffee", ["coffees"], "I like coffee and coffees."],
  ["coffee", [], "A coffee-shop is nice."], ["coffee", [], "decaf coffeehouse"], ["coffee", [], "my_coffee"], ["coffee", [], "coffee_"],
  ["coffee", [], "coffee2 and 2coffee"], ["coffee", [], "I like coffee's taste."], ["coffee", [], "I like coffee’s taste."],
  ["coffee", ["coffee's"], "I like coffee’s taste."], ["coffee", [], "I said 'coffee' twice."], ["coffee", [], "I said ‘coffee’ twice."],
  ["coffee", [], "I said ''coffee'' twice."], ["coffee", [], "I said 'coffee twice."], ["coffee", [], "I said coffee' twice."],
  ["coffee", [], "'coffee'"], ["coffee", [], "'coffee' 'coffee'"], ["coffee", [], "x'coffee'y"], ["coffee", [], "coffee coffee coffee"],
  ["coffee", [], "coffeecoffee"], ["coffee", [], "coffee.coffee"], ["coffee", [], "coffee,coffee;coffee"],
  ["cafe", [], "I go to the café."], ["café", [], "I go to the café."], ["café", [], "I go to the café."],
  ["cafe", [], "I go to the cafe⃝ today."], ["x", [], "an x́ mark"], ["coffee", [], "ＣＯＦＦＥＥ is nice"],
  ["fine", [], "a ﬁne day"], ["tea", [], "tea٣"], ["tea", [], "tea²"], ["tea", [], "teaⅧ"], ["tea", [], "tea½"],
  ["coffee", [], "coffee☕ is nice"], ["coffee", [], "\u{1F600}coffee"], ["coffee", [], "\u{10428}coffee"], ["coffee", [], "coffee\u{10428}"],
  ["coffee", [], "coffeeก"], ["สวัสดี", [], "สวัสดี ครับ"],
  ["สวัส", [], "สวัสดี"],
  ["istanbul", [], "İstanbul is big"], ["İstanbul", [], "İstanbul is big"], ["İstanbul", [], "istanbul is big"],
  ["ΟΔΥΣΣΕΑΣ", [], "οδυσσεας is here"],
  ["οδυσσεας", [], "ΟΔΥΣΣΕΑΣ is here"],
  ["σ", [], "a Σ b"], ["straße", [], "STRAẞE is long"], ["straße", [], "STRASSE is long"],
  ["ice cream", [], "I like ice cream."], ["ice cream", [], "I like ice   cream."], ["ice cream", [], "I like ice cream."],
  ["ice cream", [], "I like ice﻿cream."], ["ice cream", [], "I like ice\u0085cream."], ["ice cream", [], "I like ice cream."],
  ["ice cream", [], "I like ice\tcream."], ["ice cream", [], "I like ice\ncream."], ["ice cream", [], "I like ice cream."],
  ["ice  cream", [], "I like ice cream."], ["  ice cream  ", [], "I like ice cream."], ["ice cream", ["ice creams"], "I like ice creams."],
  ["ice cream", [], "ice cream, ice cream; ice cream"], ["ice cream", [], "ice creams"],
  ["run", ["running", "ran", "runs", "runned", "runing"], "She is running and ran; he runs. Run! runned"],
  ["run", ["running"], "Running runs run."], ["dry", ["dries", "dried", "drying", "dryed"], "It dries and dried. Drying. dry"],
  ["go", ["goes", "went", "gone", "going", "goed"], "He goes. She went. They have gone. Going go"],
  ["study", ["studies", "studied", "studying"], "She studies and studied while studying."],
  ["plan", ["planned", "planning", "plans", "planed"], "I planned, am planning, and plan. planed"],
  ["stop", ["stopped", "stopping"], "stopped stopping stop"], ["fix", ["fixes", "fixed", "fixing", "fixxed"], "fixes fixed fixing"],
  ["watch", ["watches", "watched", "watching"], "watches watched watching"], ["tie", ["ties", "tied", "tying"], "ties tied tying"],
  ["see", ["sees", "seeing", "seed"], "sees seeing"], ["agree", ["agrees", "agreed", "agreeing", "agreeing"], "agrees agreed agreeing"],
  ["dye", ["dyes", "dyed", "dyeing", "dying"], "dyes dyed dyeing"], ["hero", ["heroes", "heros"], "heroes"],
  ["wish", ["wishes"], "wishes"], ["quiz", ["quizes", "quizzes"], "quizes"], ["ski", ["skis", "skied", "skiing"], "skis skied skiing"],
  ["play", ["plays", "played", "playing"], "plays played playing"], ["child", ["children", "childs"], "children"],
  ["be", ["is", "are", "was", "were", "been", "being"], "She is, they are, it was, been"],
  ["Mouse", ["mice"], "Mice and mouse"], ["Go To", ["goes to", "went to", "go tos"], "She went to the shop. Goes to. go to"],
  ["a lot", ["a lots"], "a lot"], ["123", ["1234"], "123 and 1234"], ["covid19", [], "covid19 and COVID19"], ["24/7", [], "open 24/7 today"],
  ["dog", ["dog's", "dogs'"], "The dog's bone and the dogs' toys."], ["dog", ["dog’s"], "The dog’s bone."],
  ["dog", ["dogs'", "dogs"], "The dogs' toys and dogs."], ["dog", ["cat's"], "The dog's bone and cat's"], ["dog", [], "The dog's bone"],
  ["dog", ["dog＇s"], "The dog's bone"], ["dog", ["DOG'S"], "The dog's bone"], ["dog", ["Dog's", "dog's"], "The dog's bone"],
  ["c++", [], "I like c++ a lot"], ["c++", [], "c++c"], ["a.b", [], "axb and a.b"], ["what?", [], "what? what"], ["(hi)", [], "say (hi) now"],
  ["x|y", [], "x|y or x"], ["[x]", [], "see [x] here"], ["a{2}", [], "a{2} aa"], ["$5", [], "pay $5 now"], ["^up", [], "go ^up now"],
  ["back\\slash", [], "back\\slash here"], ["a*b", [], "aab a*b"], ["-", [], "a - b"], ["well-known", [], "A well-known fact."], ["known", [], "A well-known fact."],
  ["don't", [], "I don't know."], ["don't", [], "I don’t know."], ["don’t", [], "I don't know."], ["o'clock", [], "It is five o'clock."],
  ["'tis", [], "'tis the season"], ["rock'n'roll", [], "I love rock'n'roll!"], ["it's", ["it's"], "it's fine"],
  ["coffee", ["coffee"], "coffee"], ["coffee", ["Coffee ", "COFFEE"], "coffee"],
  ["new york", ["new yorks"], "I love New  York and new yorks."], ["new york", [], "newyork new york"],
  ["naïve", [], "a naïve idea"], ["naïve", [], "a naïve idea"], ["naïve", [], "a naïve idea"],
  ["đồng nghiệp", [], "my đồng nghiệp is here"],
  ["é", [], "é"], ["a", [], "a b"], ["i", [], "I am"], ["ab", ["abs", "abed", "abing", "abbed", "abbing"], "abbed abbing"],
];
for (const [term, inflections, text] of termCases) {
  const t = target("t-1", term, inflections.length ? { inflections } : {});
  const { draft, brief } = lesson({ targets: [t], text, level: "C2" });
  recordLesson(draft, brief, { schema: false });
}
// A bare quote variant also needs the exact quoted form in exercises and sections.
for (const text of ["'coffee' is nice", "coffee is nice", "I need 'coffee'.", "I need ‘coffee’."]) {
  const { draft, brief } = lesson({ text });
  draft.exercises[0].prompt = `Say 'coffee' now`;
  draft.sections[0].text = text;
  recordLesson(draft, brief, { schema: false });
}

// ---------------------------------------------------------------------------------------------------------------
// Story language heuristics
// ---------------------------------------------------------------------------------------------------------------
const languageTexts = [
  "I drink coffee at home.", "Coffee coffee coffee.", "coffee",
  "Tôi đang mua coffee cho bạn và một người.", "Tôi đang mua coffee cho bạn and the friend.",
  "TÔI ĐANG MUA COFFEE CHO BẠN VÀ MỘT NGƯỜI.",
  "Tôi đang mua coffee cho bạn và một người.",
  "Tôi dang mua coffee cho bạn và một nguời.",
  "tôi mua coffee", "tôi đang mua coffee", "Tôi đang mua coffee cho.", "Toi dang mua coffee cho ban va mot nguoi.",
  "Tôi đang mua cà phê.", "coffee à á â la",
  "ฉันชอบดื่ม coffee ทุกเช้า ที่บ้านของฉัน",
  "ฉันชอบ coffee", "กขคงจฉชซ coffee", "กขคงจฉช coffee",
  "I drink coffee ฉันชอบดื่มทุกเช้า every day at the home.",
  "Je bois du coffee tous les matins.", "Ich trinke coffee jeden Tag.", "我喜欢 coffee", "The coffee is good. à à",
  "an coffee", "coffee at", "I’m drinking coffee", "don't coffee", "it's coffee", "coffee-time at home",
  "À à coffee và", "tôi coffee và bạn", "tôi và bạn coffee the",
];
for (const text of languageTexts) {
  const { draft, brief } = lesson({ text: text.includes("coffee") ? text : `${text} coffee`, level: "C2", length: "short" });
  recordLesson(draft, brief, { schema: false });
}

// ---------------------------------------------------------------------------------------------------------------
// CEFR rubric: word counts at every edge for every level and length; sentence splitting; curated levels
// ---------------------------------------------------------------------------------------------------------------
const rubrics = {
  A1: { short: [60, 120, 12], medium: [100, 180, 12], long: [150, 250, 14] },
  A2: { short: [100, 180, 16], medium: [150, 250, 18], long: [220, 350, 20] },
  B1: { short: [140, 220, 20], medium: [220, 350, 24], long: [320, 500, 28] },
  B2: { short: [180, 280, 24], medium: [280, 450, 30], long: [420, 650, 34] },
  C1: { short: [220, 340, 28], medium: [340, 550, 36], long: [500, 800, 40] },
  C2: { short: [260, 400, 32], medium: [400, 650, 42], long: [600, 900, 48] },
};
for (const [level, lengths] of Object.entries(rubrics)) {
  for (const [length, [min, max, sentence]] of Object.entries(lengths)) {
    for (const [count, per] of [[min - 1, 1000], [min, 1000], [max, 1000], [max + 1, 1000], [min, sentence], [min + 5, sentence + 1], [max, sentence + 1]]) {
      const { draft, brief } = lesson({ text: words(count, per), level, length });
      recordLesson(draft, brief, { schema: false });
    }
  }
}
const sentence = (n) => `${Array.from({ length: n }, (_, i) => (i === 0 ? "coffee" : "and")).join(" ")}`;
const separators = [
  ". ", ".  ", ". ", ". ", ".　", ".﻿", ".\n", ".\r\n", ".\r", "!\n", "? ", "?\u0085", "? ", "! \n ", "\n", "\n\n\n", "\r\n", "\r\n\r\n", "\r",
  "\u0085", " ", ", ", ",\n", ".", "..", "... ", "?! ", ". \u0085", ".\u0085 ", "\t", " ", ".​ ", "。 ", ".\r\r\n", "\r\r\n",
];
for (const separator of separators) {
  const text = `${sentence(8)}${separator.startsWith(".") || separator.startsWith("?") || separator.startsWith("!") || separator.includes(",") ? "" : ""}${separator}${sentence(8)}`;
  const { draft, brief } = lesson({ text, level: "A1", length: "short" });
  recordLesson(draft, brief, { schema: false });
}
for (const text of [
  `${sentence(13)}.`, `${sentence(12)}.`, `  ${sentence(14)}  `, `Dr. Smith went home. ${sentence(13)}.`, `${sentence(20)}!`, `${sentence(7)}.\n${sentence(7)}.`,
  `${sentence(7)}\r\n${sentence(7)}`, `${sentence(7)}\r${sentence(7)}`, `${sentence(7)}\n${sentence(7)}`, `${sentence(7)}.${sentence(7)}`,
]) {
  const { draft, brief } = lesson({ text, level: "A1", length: "short" });
  recordLesson(draft, brief, { schema: false });
}
// Two sections join with a newline, which also splits sentences.
{
  const { draft, brief } = lesson({ text: `${sentence(8)}`, level: "A1", length: "short" });
  draft.sections.push({ id: "s-2", text: sentence(8), targetIds: [] });
  recordLesson(draft, brief, { schema: false });
}
const curated = ["nevertheless", "consequently", "sustainable", "ambiguous", "meticulous", "entrepreneurship", "interdisciplinary", "polysemy", "circadian", "photosynthesis"];
for (const term of curated) {
  for (const level of ["A1", "B2", "C1", "C2"]) {
    const { draft, brief } = lesson({ targets: [target("t-1", term)], level });
    recordLesson(draft, brief, { schema: false });
  }
}
for (const term of ["Sustainable", " ambiguous ", "ｓｕｓｔａｉｎａｂｌｅ", "SUSTAINABLE", "sustainable ", "﻿sustainable", "sustainables", "photo synthesis", "circadian‛", "ambig’uous", "constructors"]) {
  const { draft, brief } = lesson({ targets: [target("t-1", term)], level: "A2" });
  recordLesson(draft, brief, { schema: false });
}
{
  const { draft, brief } = lesson({
    targets: [target("t-1", "sustainable"), target("t-2", "polysemy"), target("t-3", "coffee")], level: "B2",
  });
  recordLesson(draft, brief, { schema: false });
}

// ---------------------------------------------------------------------------------------------------------------
// Fill-answer prefix issues
// ---------------------------------------------------------------------------------------------------------------
const fillCases = [
  ["I need a ___ now.", ["pen"]], ["I need a ___ now.", ["a pen", "the pen", "an apple", "pen"]], ["I need an ___ now.", ["an apple"]],
  ["I need the ___ now.", ["The pen"]], ["I need A ___ now.", ["a pen"]], ["I need THE ___ now.", ["the pen"]],
  ["I need a large ___ now.", ["a pen", "large pen"]], ["I need a  flexible ___ now.", ["the pen"]], ["I need a small ___", ["an pen"]],
  ["I need a﻿small ___", ["an pen"]], ["I need a\u0085small ___", ["an pen"]], ["I need a ſmall ___", ["the pen"]],
  ["I need a huge ___ now.", ["a pen"]], ["I need a    ___ now.", ["a pen"]], ["I need a___ now.", ["a pen"]], ["I need a ____ now.", ["a pen"]],
  ["I need a _ now.", ["a pen"]], ["A ___ is here", ["a pen"]], ["a ___", ["a pen"]], ["The ___", ["a"]], ["The ___", ["an"]], ["The ___", ["the"]],
  ["The ___", ["theory"]], ["The ___", ["another"]], ["The ___", ["a-b", "a.b"]], ["The ___", ["a\tpen", "the pen", "THE pen"]],
  ["The ___", ["The  PEN", "﻿the pen"]], ["The ___", ["ｔｈｅ pen"]], ["Mara's ___ is red.", ["the pen", "pen", "a pen"]],
  ["Mara’s ___ is red.", ["the pen"]], ["MARA's ___", ["the pen"]], ["mara's ___", ["the pen"]], ["Mara's  ___", ["an apple"]],
  ["Mr's ___", ["the pen"]], ["M's ___", ["the pen"]], ["X".concat("y".repeat(31), "'s ___"), ["the pen"]], ["X".concat("y".repeat(32), "'s ___"), ["the pen"]],
  ["Anna's pen and Bob's ___", ["the end"]], ["I want to ___ now.", ["to run", "run", "To run", "to"]], ["I want TO ___ now.", ["to run"]],
  ["I want to ___", ["to run"]], ["I want to run to ___", ["to run", "the end"]], ["into ___", ["to run"]], ["to___", ["to run"]],
  ["want to ___ and a ___", ["a pen", "to run", "the end"]], ["a ___ to ___", ["to run", "a pen"]], ["I need a ___ and a ___", ["the pen"]],
  ["She said: a ___ and Mara's ___", ["the pen", "to go"]], ["It's a ___", ["a pen"]], ["It’s the ___", ["the pen"]],
  ["The don't a ___", ["a pen"]], ["_a ___", ["a pen"]], ["'a ___", ["a pen"]], ["éa ___", ["a pen"]], ["1a ___", ["a pen"]], ["a_ ___", ["a pen"]],
  ["\u{1F600} a ___", ["a pen"]], ["\u{1F600} to ___ \u{1F600} a ___", ["to run", "a pen"]], ["No blank a here", ["a pen"]], ["a ___", ["", " "].slice(0, 0).concat(["x"])],
  ["The ___ is the ___", ["the", "pen"]], ["a ___", ["the pen", "The Pen"]], ["a ___", ["A  pen", "a", "AN"]],
  ["Choose a ___.", ["a\n"]], ["Choose a ___.", ["\na"]], ["Choose a ___ please", ["An orange"]],
];
for (const [prompt, answers] of fillCases) {
  const { draft, brief } = lesson();
  draft.exercises[1] = { kind: "fill", id: "f-x", prompt, targetIds: ["t-coffee"], acceptedAnswers: answers };
  recordLesson(draft, brief, { schema: false });
}

// ---------------------------------------------------------------------------------------------------------------
// Exercises (schema) and practice grading
// ---------------------------------------------------------------------------------------------------------------
const baseMeaning = () => ({
  kind: "meaning", id: "ex-m", prompt: "Pick the meaning.", targetIds: ["t-1"],
  choices: [{ id: "c-a", text: "Alpha" }, { id: "c-b", text: "Beta" }, { id: "c-c", text: "Gamma" }, { id: "c-d", text: "Delta" }],
  answerChoiceIds: ["c-c", "c-a"],
});
const baseFill = () => ({
  kind: "fill", id: "ex-f", prompt: "Say it.", targetIds: ["t-1"],
  acceptedAnswers: ["don't stop", "Color!", "grab a cup", "café"],
});
const baseOrder = () => ({
  kind: "order", id: "ex-o", prompt: "Order.", targetIds: ["t-1"],
  tokens: [{ id: "k-b", text: "b" }, { id: "k-a", text: "a" }, { id: "k-c", text: "c" }],
  acceptedOrders: [["k-a", "k-b", "k-c"], ["k-c", "k-b", "k-a"]],
});
const baseRetell = () => ({ kind: "retell", id: "ex-r", prompt: "Retell.", targetIds: ["t-1"], hints: ["one", "two"] });
const ids = (n, prefix = "c") => Array.from({ length: n }, (_, i) => `${prefix}-${i}`);
const exerciseVariants = {
  "meaning": [baseMeaning, () => {}],
  "meaning single answer": [baseMeaning, (e) => { e.answerChoiceIds = ["c-a"]; }],
  "meaning all answers": [baseMeaning, (e) => { e.answerChoiceIds = ["c-a", "c-b", "c-c", "c-d"]; }],
  "meaning answer unknown": [baseMeaning, (e) => { e.answerChoiceIds = ["c-z"]; }],
  "meaning answer duplicate": [baseMeaning, (e) => { e.answerChoiceIds = ["c-a", "c-a"]; }],
  "meaning answers empty": [baseMeaning, (e) => { e.answerChoiceIds = []; }],
  "meaning answers 9": [baseMeaning, (e) => { e.choices = ids(8).map((id) => ({ id, text: `t ${id}` })); e.answerChoiceIds = [...ids(8), "c-0"]; }],
  "meaning answers 8": [baseMeaning, (e) => { e.choices = ids(8).map((id) => ({ id, text: `t ${id}` })); e.answerChoiceIds = ids(8); }],
  "meaning choices 1": [baseMeaning, (e) => { e.choices = [e.choices[0]]; e.answerChoiceIds = ["c-a"]; }],
  "meaning choices 2": [baseMeaning, (e) => { e.choices = e.choices.slice(0, 2); e.answerChoiceIds = ["c-a"]; }],
  "meaning choices 9": [baseMeaning, (e) => { e.choices = ids(9).map((id) => ({ id, text: `t ${id}` })); e.answerChoiceIds = ["c-0"]; }],
  "meaning choice id duplicate": [baseMeaning, (e) => { e.choices[1].id = "c-a"; }],
  "meaning choice text duplicate": [baseMeaning, (e) => { e.choices[1].text = "Alpha"; }],
  "meaning choice text case differs": [baseMeaning, (e) => { e.choices[1].text = "ALPHA"; }],
  "meaning choice text blank": [baseMeaning, (e) => { e.choices[1].text = " "; }],
  "meaning choice text 300": [baseMeaning, (e) => { e.choices[1].text = "x".repeat(300); }],
  "meaning choice text 301": [baseMeaning, (e) => { e.choices[1].text = "x".repeat(301); }],
  "meaning choice extra key": [baseMeaning, (e) => { e.choices[1].note = 1; }],
  "meaning choice id bad": [baseMeaning, (e) => { e.choices[1].id = "bad id"; }],
  "meaning targetIds empty": [baseMeaning, (e) => { e.targetIds = []; }],
  "meaning targetIds 12": [baseMeaning, (e) => { e.targetIds = ids(12, "t"); }],
  "meaning targetIds 13": [baseMeaning, (e) => { e.targetIds = ids(13, "t"); }],
  "meaning targetIds duplicate": [baseMeaning, (e) => { e.targetIds = ["t-1", "t-1"]; }],
  "meaning prompt 1200": [baseMeaning, (e) => { e.prompt = "p".repeat(1200); }],
  "meaning prompt 1201": [baseMeaning, (e) => { e.prompt = "p".repeat(1201); }],
  "meaning prompt blank": [baseMeaning, (e) => { e.prompt = " "; }],
  "meaning extra key": [baseMeaning, (e) => { e.hints = []; }],
  "meaning missing answers": [baseMeaning, (e) => { delete e.answerChoiceIds; }],
  "meaning id empty": [baseMeaning, (e) => { e.id = ""; }],
  "fill": [baseFill, () => {}],
  "fill answers duplicate": [baseFill, (e) => { e.acceptedAnswers = ["a", "a"]; }],
  "fill answers case differs": [baseFill, (e) => { e.acceptedAnswers = ["a", "A"]; }],
  "fill answers empty": [baseFill, (e) => { e.acceptedAnswers = []; }],
  "fill answers 8": [baseFill, (e) => { e.acceptedAnswers = ids(8, "a"); }],
  "fill answers 9": [baseFill, (e) => { e.acceptedAnswers = ids(9, "a"); }],
  "fill answer 300": [baseFill, (e) => { e.acceptedAnswers = ["x".repeat(300)]; }],
  "fill answer 301": [baseFill, (e) => { e.acceptedAnswers = ["x".repeat(301)]; }],
  "fill answer astral 150": [baseFill, (e) => { e.acceptedAnswers = ["\u{1F600}".repeat(150)]; }],
  "fill answer astral 151": [baseFill, (e) => { e.acceptedAnswers = ["\u{1F600}".repeat(151)]; }],
  "fill answer blank": [baseFill, (e) => { e.acceptedAnswers = ["﻿"]; }],
  "fill answer nel": [baseFill, (e) => { e.acceptedAnswers = ["\u0085"]; }],
  "fill answer punctuation only": [baseFill, (e) => { e.acceptedAnswers = ["?!."]; }],
  "fill extra key": [baseFill, (e) => { e.choices = []; }],
  "retell": [baseRetell, () => {}],
  "retell no hints": [baseRetell, (e) => { delete e.hints; }],
  "retell hints null": [baseRetell, (e) => { e.hints = null; }],
  "retell hints empty": [baseRetell, (e) => { e.hints = []; }],
  "retell hints 8": [baseRetell, (e) => { e.hints = ids(8, "h"); }],
  "retell hints 9": [baseRetell, (e) => { e.hints = ids(9, "h"); }],
  "retell hint blank": [baseRetell, (e) => { e.hints = [" "]; }],
  "retell hint 301": [baseRetell, (e) => { e.hints = ["x".repeat(301)]; }],
  "retell extra key": [baseRetell, (e) => { e.acceptedAnswers = ["a"]; }],
  "order": [baseOrder, () => {}],
  "order tokens 1": [baseOrder, (e) => { e.tokens = [e.tokens[0]]; e.acceptedOrders = [["k-b"]]; }],
  "order tokens 2": [baseOrder, (e) => { e.tokens = e.tokens.slice(0, 2); e.acceptedOrders = [["k-a", "k-b"]]; }],
  "order tokens 32": [baseOrder, (e) => { e.tokens = ids(32, "k").map((id) => ({ id, text: id })); e.acceptedOrders = [ids(32, "k")]; }],
  "order tokens 33": [baseOrder, (e) => { e.tokens = ids(33, "k").map((id) => ({ id, text: id })); e.acceptedOrders = [ids(33, "k")]; }],
  "order token id duplicate": [baseOrder, (e) => { e.tokens[1].id = "k-b"; }],
  "order token text 120": [baseOrder, (e) => { e.tokens[0].text = "x".repeat(120); }],
  "order token text 121": [baseOrder, (e) => { e.tokens[0].text = "x".repeat(121); }],
  "order token text blank": [baseOrder, (e) => { e.tokens[0].text = ""; }],
  "order accepted missing token": [baseOrder, (e) => { e.acceptedOrders = [["k-a", "k-b"]]; }],
  "order accepted extra token": [baseOrder, (e) => { e.acceptedOrders = [["k-a", "k-b", "k-c", "k-a"]]; }],
  "order accepted repeats token": [baseOrder, (e) => { e.acceptedOrders = [["k-a", "k-a", "k-c"]]; }],
  "order accepted unknown token": [baseOrder, (e) => { e.acceptedOrders = [["k-a", "k-b", "k-z"]]; }],
  "order accepted one entry": [baseOrder, (e) => { e.acceptedOrders = [["k-a"]]; }],
  "order accepted empty": [baseOrder, (e) => { e.acceptedOrders = []; }],
  "order accepted 8": [baseOrder, (e) => { e.acceptedOrders = Array.from({ length: 8 }, () => ["k-a", "k-b", "k-c"]); }],
  "order accepted 9": [baseOrder, (e) => { e.acceptedOrders = Array.from({ length: 9 }, () => ["k-a", "k-b", "k-c"]); }],
  "order accepted number": [baseOrder, (e) => { e.acceptedOrders = [[1, 2, 3]]; }],
  "order extra key": [baseOrder, (e) => { e.hints = []; }],
};
for (const [, [make, edit]] of Object.entries(exerciseVariants)) {
  const exercise = make();
  edit(exercise);
  record("exercise", [exercise]);
}
for (const bad of [null, [], "meaning", 5, {}, { kind: "meaning" }, { kind: null }, { kind: "Meaning", id: "x" }, { kind: "retell", id: "x", prompt: "p", targetIds: ["t"], hints: null }]) record("exercise", [bad]);

const gradeExercise = (make, edit = () => {}) => { const e = make(); edit(e); return e; };
const meaning = baseMeaning();
for (const answer of [
  "c-a", "c-c", ["c-a", "c-c"], ["c-c", "c-a"], ["c-a"], ["c-c"], ["c-a", "c-b"], ["c-a", "c-c", "c-d"], ["c-a", "c-c", "c-z"], ["c-a", "c-a"], ["c-z"], "c-z", "",
  [], ["c-a", "c-b", "c-c", "c-d", "c-a", "c-b", "c-c", "c-d", "c-a"], [1], [null], ["c-a", 5], 5, null, undefined, {}, true, [["c-a"]], ["C-A"], [" c-a"],
  ["c-d", "c-b", "c-c", "c-a"],
]) record("grade_practice", [meaning, answer === undefined ? null : answer]);
{
  const eight = gradeExercise(baseMeaning, (e) => { e.choices = ids(8).map((id) => ({ id, text: `t ${id}` })); e.answerChoiceIds = ["c-7", "c-0", "c-3"]; });
  for (const answer of [ids(8), ["c-3", "c-0", "c-7"], ["c-0", "c-3", "c-7"], ["c-7", "c-3"], ["c-1", "c-0", "c-10"]]) record("grade_practice", [eight, answer]);
  const ordering = gradeExercise(baseMeaning, (e) => { e.choices = [{ id: "c-10", text: "ten" }, { id: "c-2", text: "two" }, { id: "C-1", text: "Big one" }, { id: "c-1", text: "one" }]; e.answerChoiceIds = ["c-2", "c-10", "C-1"]; });
  for (const answer of [["c-10", "C-1", "c-2"], ["C-1", "c-10", "c-2"], ["c-2", "c-10"], ["c-1", "c-2", "c-10"]]) record("grade_practice", [ordering, answer]);
}
const fill = baseFill();
for (const answer of [
  "don't stop", "Don’t stop", "DONʼT STOP", "don＇t stop!", "don❛t stop", "don❜t stop", "donꞌt stop", "don′t stop", "don´t stop", "don`t stop",
  "color", "Colour", "color!!!", "color?!.", "  color  ", "color .", "color . !", "col,or", "color,", ",color", "grab,a,cup", "grab   a\tcup", "grab a cup", "grab﻿a cup",
  "grab\u0085a cup", "﻿grab a cup﻿", "\u0085grab a cup", "café", "café", "CAFÉ", "CAFÉ!", "cafe", "", " ", "...", "?!", ",", " , ", "\u0085", "a".repeat(300),
  "a".repeat(301), "\u{1F600}".repeat(150), "\u{1F600}".repeat(151), 5, null, ["color"], {}, true, "color\n", "\ncolor", "color.\n", "color!.?x", "x.y!", "ΟΔΟΣ", "İ", "straẞe", "ǅ",
  "GRAB A CUP", "grab a cup.", "grab a cup?", "Grab a cup!!", "grab a cup…", "grab a cup。",
]) record("grade_practice", [fill, answer]);
{
  const accents = gradeExercise(baseFill, (e) => { e.acceptedAnswers = ["İstanbul", "ΟΔΥΣΣΕΑΣ", "Σ", "ΣΑ", "aΣ.", "STRAẞE", "ǅx", "é", "Å", "ẛ̣", "ﬁ"]; });
  for (const answer of ["i̇stanbul", "οδυσσεας", "σ", "ς", "σα", "aς", "aσ", "straße", "ǆx", "é", "å", "ẛ̣", "ṩ", "fi", "ﬁ", "İSTANBUL", "ΟΔΥΣΣΕΑΣ"]) {
    record("grade_practice", [accents, answer]);
  }
  const unnormalizable = gradeExercise(baseFill, (e) => { e.acceptedAnswers = ["fine", "!!!"]; });
  for (const answer of ["fine", "other", 5, ""]) record("grade_practice", [unnormalizable, answer]);
  const longAnswer = gradeExercise(baseFill, (e) => { e.acceptedAnswers = ["x".repeat(300)]; });
  for (const answer of ["x".repeat(300), "x".repeat(299), `${"x".repeat(299)}.`]) record("grade_practice", [longAnswer, answer]);
  const apostrophes = gradeExercise(baseFill, (e) => { e.acceptedAnswers = ["it’s", "O‘Neil", "rockʼn’roll"]; });
  for (const answer of ["it's", "o'neil", "ROCK'N'ROLL", "it’s", "its"]) record("grade_practice", [apostrophes, answer]);
}
const order = baseOrder();
for (const answer of [
  ["k-a", "k-b", "k-c"], ["k-c", "k-b", "k-a"], ["k-b", "k-a", "k-c"], ["k-a", "k-b"], ["k-a"], [], ["k-a", "k-b", "k-c", "k-a"], ["k-a", "k-a", "k-c"], ["k-a", "k-b", "k-z"],
  ["k-a", 1, "k-c"], [null], "k-a", "k-a,k-b,k-c", null, 5, {}, [["k-a"]], ["K-A", "k-b", "k-c"], ids(33, "k"),
]) record("grade_practice", [order, answer]);
{
  const big = gradeExercise(baseOrder, (e) => { e.tokens = ids(32, "k").map((id) => ({ id, text: id })); e.acceptedOrders = [ids(32, "k")]; });
  for (const answer of [ids(32, "k"), [...ids(32, "k")].reverse(), ids(31, "k"), [...ids(32, "k"), "k-0"]]) record("grade_practice", [big, answer]);
}
const retell = baseRetell();
for (const answer of [
  "She went home.", "  She   went\thome.  ", "She’s  home", "it‘s ʼokʼ ＇x＇ ❛x❜ ꞌx′ ´", "﻿  text     end ﻿", "text\u0085end", "café and café",
  "line one\nline two\r\nline three", "x".repeat(24_000), "x".repeat(24_001), `${"x".repeat(23_999)}\u{1F600}`, "\u{1F600}".repeat(12_000), "\u{1F600}".repeat(12_001), "", "   ", "　﻿\t", "\u0085",
  "Keeps Case, punctuation!?.", "a,b", 5, null, ["x"], {}, true,
]) record("grade_practice", [retell, answer]);
record("grade_practice", [gradeExercise(baseRetell, (e) => { delete e.hints; e.targetIds = ["t-1", "t-2"]; }), "ok"]);
// Invalid exercises fail before the answer is looked at.
for (const bad of [
  null, {}, [], "x", { kind: "meaning" }, gradeExercise(baseMeaning, (e) => { e.answerChoiceIds = ["c-z"]; }), gradeExercise(baseFill, (e) => { e.acceptedAnswers = []; }),
  gradeExercise(baseOrder, (e) => { e.acceptedOrders = [["k-a"]]; }), gradeExercise(baseRetell, (e) => { e.extra = 1; }), gradeExercise(baseMeaning, (e) => { e.choices[1].text = e.choices[0].text; }),
]) {
  for (const answer of ["c-a", ["k-a"], "x"]) record("grade_practice", [bad, answer]);
}
// Exercises from the lesson corpus grade too.
for (const e of exercisesFor(target("t-1", "coffee"))) {
  for (const answer of ["c-1", ["c-1"], ["c-2"], "coffee", "Coffee.", ["k-1", "k-2"], ["k-2", "k-1"], "Retold story."]) record("grade_practice", [e, answer]);
}

// ---------------------------------------------------------------------------------------------------------------
// Mindmap graphs
// ---------------------------------------------------------------------------------------------------------------
const mindNode = (id, term, extra = {}) => ({
  id, term, sense: `sense of ${term}`, definition: `Definition of ${term}.`, translationVi: "nghĩa", example: `Example ${term}.`,
  evidence: { status: "dictionary", source: "local" }, ...extra,
});
const mindGraph = () => ({
  rootNodeId: "n-root",
  nodes: [mindNode("n-root", "food"), mindNode("n-a", "bread", { ipa: "/bred/", partOfSpeech: "noun" }), mindNode("n-b", "rice"), mindNode("n-c", "soup")],
  edges: [
    { id: "e-1", source: "n-root", target: "n-a", kind: "category", evidence: { status: "dictionary" } },
    { id: "e-2", source: "n-root", target: "n-b", kind: "category", evidence: { status: "user" } },
    { id: "e-3", source: "n-a", target: "n-b", kind: "synonym", evidence: { status: "unverified" } },
  ],
  studyGroups: [
    { id: "g-1", title: "Staples", translationVi: "Món chính", nodeIds: ["n-a", "n-b"], example: "I eat bread and rice.", exampleTranslationVi: "Tôi ăn bánh mì và cơm." },
    { id: "g-2", title: "Warm", translationVi: "Ấm", nodeIds: ["n-c"], example: "Soup is warm.", exampleTranslationVi: "Súp ấm.", illustration: { prompt: "A bowl of soup", alt: "Soup" } },
  ],
});
const graphMutations = {
  "base": () => {},
  "no study groups": (g) => { delete g.studyGroups; },
  "study groups null": (g) => { g.studyGroups = null; },
  "study groups empty": (g) => { g.studyGroups = []; },
  "study groups 9": (g) => { g.studyGroups = Array.from({ length: 9 }, (_, i) => ({ id: `g-${i}`, title: "t", translationVi: "t", nodeIds: ["n-a"], example: "e", exampleTranslationVi: "e" })); },
  "study groups 8": (g) => { g.studyGroups = Array.from({ length: 8 }, (_, i) => ({ id: `g-${i}`, title: "t", translationVi: "t", nodeIds: ["n-a"], example: "e", exampleTranslationVi: "e" })); },
  "no edges": (g) => { g.edges = []; },
  "edges 121": (g) => { g.edges = Array.from({ length: 121 }, (_, i) => ({ id: `e-${i}`, source: "n-root", target: "n-a", kind: "category", evidence: { status: "user" } })); },
  "nodes empty": (g) => { g.nodes = []; },
  "nodes 41": (g) => { g.nodes = Array.from({ length: 41 }, (_, i) => mindNode(i === 0 ? "n-root" : `n-${i}`, `w${i}`)); g.edges = []; g.studyGroups = undefined; },
  "nodes 40": (g) => { g.nodes = Array.from({ length: 40 }, (_, i) => mindNode(i === 0 ? "n-root" : `n-${i}`, `w${i}`)); g.edges = []; delete g.studyGroups; },
  "root missing": (g) => { g.rootNodeId = "n-zzz"; },
  "root bad id": (g) => { g.rootNodeId = "bad id"; },
  "root null": (g) => { g.rootNodeId = null; },
  "unknown key": (g) => { g.extra = 1; },
  "node missing term": (g) => { delete g.nodes[1].term; },
  "node term 81": (g) => { g.nodes[1].term = "x".repeat(81); },
  "node term blank": (g) => { g.nodes[1].term = " "; },
  "node sense 501": (g) => { g.nodes[1].sense = "x".repeat(501); },
  "node definition 601": (g) => { g.nodes[1].definition = "x".repeat(601); },
  "node example 601": (g) => { g.nodes[1].example = "x".repeat(601); },
  "node pos 40": (g) => { g.nodes[1].partOfSpeech = "x".repeat(40); },
  "node pos 41": (g) => { g.nodes[1].partOfSpeech = "x".repeat(41); },
  "node pos null": (g) => { g.nodes[1].partOfSpeech = null; },
  "node ipa 120": (g) => { g.nodes[1].ipa = "x".repeat(120); },
  "node ipa 121": (g) => { g.nodes[1].ipa = "x".repeat(121); },
  "node ipa blank": (g) => { g.nodes[1].ipa = ""; },
  "node ipa null": (g) => { g.nodes[1].ipa = null; },
  "node evidence missing": (g) => { delete g.nodes[1].evidence; },
  "node evidence bad": (g) => { g.nodes[1].evidence = { status: "guess" }; },
  "node extra key": (g) => { g.nodes[1].color = "red"; },
  "node id astral": (g) => { g.nodes[1].id = "n-\u{1F600}"; },
  "edge kind bad": (g) => { g.edges[0].kind = "friend"; },
  "edge kind word-family": (g) => { g.edges[0].kind = "word-family"; },
  "edge kind related-concept": (g) => { g.edges[0].kind = "related-concept"; },
  "edge kind collocation situation antonym": (g) => { g.edges[0].kind = "collocation"; g.edges[1].kind = "situation"; g.edges[2].kind = "antonym"; },
  "edge evidence missing": (g) => { delete g.edges[0].evidence; },
  "edge extra key": (g) => { g.edges[0].weight = 1; },
  "edge source bad id": (g) => { g.edges[0].source = "-x"; },
  "group title 121": (g) => { g.studyGroups[0].title = "x".repeat(121); },
  "group translation 301": (g) => { g.studyGroups[0].translationVi = "x".repeat(301); },
  "group nodeIds empty": (g) => { g.studyGroups[0].nodeIds = []; },
  "group nodeIds 6": (g) => { g.studyGroups[0].nodeIds = ["n-a", "n-b", "n-a", "n-b", "n-a", "n-b"]; },
  "group nodeIds 7": (g) => { g.studyGroups[0].nodeIds = ["n-a", "n-b", "n-a", "n-b", "n-a", "n-b", "n-a"]; },
  "group example blank": (g) => { g.studyGroups[0].example = " "; },
  "group illustration blank": (g) => { g.studyGroups[1].illustration = { prompt: "", alt: "x" }; },
  "group illustration null": (g) => { g.studyGroups[1].illustration = null; },
  "group illustration extra": (g) => { g.studyGroups[1].illustration = { prompt: "p", alt: "a", size: 1 }; },
  "group illustration prompt 1201": (g) => { g.studyGroups[1].illustration = { prompt: "x".repeat(1201), alt: "a" }; },
  "group illustration alt 501": (g) => { g.studyGroups[1].illustration = { prompt: "p", alt: "x".repeat(501) }; },
  "group extra key": (g) => { g.studyGroups[0].order = 1; },
  // structural
  "duplicate node id": (g) => { g.nodes[2].id = "n-a"; },
  "duplicate edge id": (g) => { g.edges[1].id = "e-1"; },
  "node id equals edge id": (g) => { g.edges[0].id = "n-a"; },
  "group id equals node id": (g) => { g.studyGroups[0].id = "n-c"; },
  "group id equals edge id": (g) => { g.studyGroups[1].id = "e-2"; },
  "duplicate group id": (g) => { g.studyGroups[1].id = "g-1"; },
  "root dangling": (g) => { g.rootNodeId = "n-gone"; g.studyGroups[0].nodeIds = ["n-a", "n-b"]; },
  "edge source dangling": (g) => { g.edges[0].source = "n-gone"; },
  "edge target dangling": (g) => { g.edges[0].target = "n-gone"; },
  "edge both dangling": (g) => { g.edges[0].source = "n-x"; g.edges[0].target = "n-y"; },
  "self edge": (g) => { g.edges[2].target = "n-a"; },
  "self edge dangling": (g) => { g.edges[2].source = "n-x"; g.edges[2].target = "n-x"; },
  "duplicate relation": (g) => { g.edges.push({ id: "e-4", source: "n-a", target: "n-b", kind: "synonym", evidence: { status: "user" } }); },
  "same pair other kind": (g) => { g.edges.push({ id: "e-4", source: "n-a", target: "n-b", kind: "antonym", evidence: { status: "user" } }); },
  "reverse relation": (g) => { g.edges.push({ id: "e-4", source: "n-b", target: "n-a", kind: "synonym", evidence: { status: "user" } }); },
  "root in group": (g) => { g.studyGroups[0].nodeIds = ["n-root", "n-a", "n-b"]; },
  "group dangling node": (g) => { g.studyGroups[1].nodeIds = ["n-c", "n-gone"]; },
  "group duplicate node across": (g) => { g.studyGroups[1].nodeIds = ["n-c", "n-a"]; },
  "group duplicate node within": (g) => { g.studyGroups[1].nodeIds = ["n-c", "n-c"]; },
  "missing member": (g) => { g.studyGroups[1].nodeIds = ["n-a"]; g.studyGroups[0].nodeIds = ["n-a", "n-b"]; },
  "two missing members": (g) => { g.studyGroups = [g.studyGroups[0]]; g.studyGroups[0].nodeIds = ["n-a"]; },
  "root group dangling dup": (g) => { g.studyGroups[0].nodeIds = ["n-root", "n-root", "n-gone", "n-gone"]; },
  "everything wrong": (g) => {
    g.nodes[2].id = "n-a"; g.edges[0].source = "n-q"; g.edges[1].target = "n-root"; g.edges[1].source = "n-root"; g.studyGroups[0].nodeIds = ["n-root", "n-zz"]; g.studyGroups[1].id = "n-a";
  },
  "single root node": (g) => { g.nodes = [g.nodes[0]]; g.edges = []; delete g.studyGroups; },
  "single root node with groups": (g) => { g.nodes = [g.nodes[0]]; g.edges = []; g.studyGroups = [{ id: "g-1", title: "t", translationVi: "t", nodeIds: ["n-root"], example: "e", exampleTranslationVi: "e" }]; },
};
for (const [, edit] of Object.entries(graphMutations)) {
  const graph = mindGraph();
  edit(graph);
  record("mindmap_graph", [graph]);
  record("validate_mindmap_graph", [graph]);
}
for (const bad of [null, [], "graph", 5, {}, true]) {
  record("mindmap_graph", [bad]);
  record("validate_mindmap_graph", [bad]);
}

await mkdir(path.dirname(outFile), { recursive: true });
await writeFile(outFile, `${cases.join("\n")}\n`);
const perFn = {};
for (const line of cases) {
  const name = JSON.parse(line).fn;
  perFn[name] = (perFn[name] ?? 0) + 1;
}
console.log(`wrote ${cases.length} cases to ${path.relative(root, outFile)}`);
console.table(perFn);
