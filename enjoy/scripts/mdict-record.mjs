// Builds small MDX/MDD fixtures and records what @divisey/js-mdict (the library
// src/main/mdict.ts uses) answers for them. The Rust reader (src-tauri/src/mdict) and the
// mdict-* handlers are tested against rust/app-cases/mdict/cases.json (ADR-011).
//
//   node scripts/mdict-record.mjs      (from enjoy/, with node_modules installed)
//
// The writer emits MDict format 2.0 and 1.2, UTF-8 and UTF-16 keys, stored / zlib / LZO
// blocks, Encrypted=2 key info and a StyleSheet, so every reader branch has a case.
import { createRequire } from "node:module";
import fs from "node:fs";
import path from "node:path";
import zlib from "node:zlib";
import crypto from "node:crypto";
import { fileURLToPath } from "node:url";

const require = createRequire(import.meta.url);
const { Mdict } = require("@divisey/js-mdict");
const ripemdModule = require("@divisey/js-mdict/lib/ripemd128.js");
const ripemd128 = (ripemdModule.default ?? ripemdModule).ripemd128;

const root = path.dirname(fileURLToPath(import.meta.url));
const out = path.join(root, "..", "rust", "app-cases", "mdict");
const fixtures = path.join(out, "fixtures");
fs.rmSync(out, { recursive: true, force: true });
fs.mkdirSync(fixtures, { recursive: true });

// ---------- writer ----------

const adler32 = (buf) => {
  let a = 1;
  let b = 0;
  for (const byte of buf) {
    a = (a + byte) % 65521;
    b = (b + a) % 65521;
  }
  return ((b << 16) | a) >>> 0;
};
const u8 = (n) => Buffer.from([n]);
const u16 = (n) => {
  const b = Buffer.alloc(2);
  b.writeUInt16BE(n);
  return b;
};
const u32 = (n) => {
  const b = Buffer.alloc(4);
  b.writeUInt32BE(n);
  return b;
};
const u64 = (n) => {
  const b = Buffer.alloc(8);
  b.writeBigUInt64BE(BigInt(n));
  return b;
};

// A valid LZO1X stream that only holds literals: enough to drive the LZO branch.
const lzoStore = (data) => {
  if (data.length === 0 || data.length > 200) throw new Error("lzoStore: 1..200 bytes only");
  return Buffer.concat([u8(17 + data.length), data, Buffer.from([0x11, 0, 0])]);
};

// type 0 stored, 1 lzo, 2 zlib (a little-endian u32); then the big-endian adler32 of the plain data, then the payload.
const packBlock = (plain, type) => {
  const payload = type === 0 ? plain : type === 1 ? lzoStore(plain) : zlib.deflateSync(plain);
  return Buffer.concat([Buffer.from([type, 0, 0, 0]), u32(adler32(plain)), payload]);
};

const fastEncrypt = (data, key) => {
  const b = Buffer.from(data);
  let previous = 0x36;
  for (let i = 0; i < b.length; i++) {
    let t = (b[i] ^ previous ^ (i & 0xff) ^ key[i % key.length]) & 0xff;
    t = ((t >> 4) | (t << 4)) & 0xff;
    previous = t;
    b[i] = t;
  }
  return b;
};
const mdxEncrypt = (block) => {
  const seed = Buffer.concat([block.subarray(4, 8), Buffer.from([0x95, 0x36, 0, 0])]);
  const key = Buffer.from(ripemd128(seed));
  return Buffer.concat([block.subarray(0, 8), fastEncrypt(block.subarray(8), key)]);
};

/**
 * entries: [{ key, data: Buffer }]. options: version (1.2|2.0), utf16, encrypt (0|2),
 * keyPerBlock, recordsPerBlock, keyTypes[], recordTypes[] (cycled), styleSheet, ext.
 */
const build = (entries, options) => {
  const { version = 2.0, utf16 = false, encrypt = 0, keyPerBlock = 2, recordsPerBlock = 3 } = options;
  const keyTypes = options.keyTypes ?? [2];
  const recordTypes = options.recordTypes ?? [2];
  const v2 = version >= 2.0;
  const num = v2 ? u64 : u32;
  const keyBytes = (key) => Buffer.from(key, utf16 ? "utf16le" : "utf8");
  const term = utf16 ? Buffer.from([0, 0]) : Buffer.from([0]);
  const keyUnits = (key) => (utf16 ? key.length : keyBytes(key).length);

  // records
  let offset = 0;
  const starts = entries.map((entry) => {
    const start = offset;
    offset += entry.data.length;
    return start;
  });
  const recordBlocks = [];
  for (let i = 0; i < entries.length; i += recordsPerBlock) {
    const plain = Buffer.concat(entries.slice(i, i + recordsPerBlock).map((entry) => entry.data));
    recordBlocks.push({ plain, packed: packBlock(plain, recordTypes[recordBlocks.length % recordTypes.length]) });
  }
  const recordInfo = Buffer.concat(recordBlocks.flatMap((block) => [num(block.packed.length), num(block.plain.length)]));
  const recordBody = Buffer.concat(recordBlocks.map((block) => block.packed));
  const recordHeader = Buffer.concat([
    num(recordBlocks.length),
    num(entries.length),
    num(recordInfo.length),
    num(recordBody.length),
  ]);

  // keys
  const keyBlocks = [];
  for (let i = 0; i < entries.length; i += keyPerBlock) {
    const slice = entries.slice(i, i + keyPerBlock);
    const plain = Buffer.concat(slice.flatMap((entry, j) => [num(starts[i + j]), keyBytes(entry.key), term]));
    keyBlocks.push({
      plain,
      packed: packBlock(plain, keyTypes[keyBlocks.length % keyTypes.length]),
      count: slice.length,
      first: slice[0].key,
      last: slice[slice.length - 1].key,
    });
  }
  const keySize = v2 ? u16 : u8;
  const infoKey = (key) => Buffer.concat([keySize(keyUnits(key)), keyBytes(key), v2 ? term : Buffer.alloc(0)]);
  let keyInfo = Buffer.concat(
    keyBlocks.flatMap((block) => [
      num(block.count),
      infoKey(block.first),
      infoKey(block.last),
      num(block.packed.length),
      num(block.plain.length),
    ]),
  );
  const keyInfoPlainSize = keyInfo.length;
  if (v2) {
    let packed = Buffer.concat([Buffer.from([2, 0, 0, 0]), u32(adler32(keyInfo)), zlib.deflateSync(keyInfo)]);
    if (encrypt === 2) packed = mdxEncrypt(packed);
    keyInfo = packed;
  }
  const keyBody = Buffer.concat(keyBlocks.map((block) => block.packed));
  const keyHeader = v2
    ? Buffer.concat([num(keyBlocks.length), num(entries.length), num(keyInfoPlainSize), num(keyInfo.length), num(keyBody.length)])
    : Buffer.concat([num(keyBlocks.length), num(entries.length), num(keyInfo.length), num(keyBody.length)]);

  // header
  const attrs = {
    GeneratedByEngineVersion: version.toFixed(1),
    RequiredEngineVersion: version.toFixed(1),
    Encrypted: String(encrypt),
    Encoding: options.ext === "mdd" ? "" : utf16 ? "UTF-16" : "UTF-8",
    Format: "Html",
    KeyCaseSensitive: "No",
    Title: "fixture",
    ...(options.styleSheet ? { StyleSheet: options.styleSheet } : {}),
  };
  const escape = (v) => v.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;");
  const headerText = `<Dictionary ${Object.entries(attrs)
    .map(([k, v]) => `${k}="${escape(v)}"`)
    .join(" ")}/>\r\n\0`;
  const header = Buffer.from(headerText, "utf16le");
  return Buffer.concat([
    u32(header.length),
    header,
    Buffer.from(u32(adler32(header)).reverse()),
    keyHeader,
    v2 ? u32(adler32(keyHeader)) : Buffer.alloc(0),
    keyInfo,
    keyBody,
    recordHeader,
    recordInfo,
    recordBody,
  ]);
};

// ---------- fixtures ----------

const text = (s) => Buffer.from(s, "utf8");
const def = (s) => text(`${s}\r\n\0`);
const mdxEntries = [
  { key: "hello", data: def("<b>hello</b> a greeting") },
  { key: "Hello World", data: def("two words") },
  { key: "don't", data: def("apostrophe") },
  { key: "a.b", data: def("dotted") },
  { key: "dup", data: def("first dup") },
  { key: "dup", data: def("second dup") },
  { key: "snake_case", data: def("underscore") },
  { key: "price$", data: def("dollar") },
  { key: "back\\slash", data: def("backslash") },
  { key: "see-hello", data: text("@@@LINK=hello") },
  { key: "see-hello-crlf", data: def("@@@LINK=hello") },
  { key: "loop", data: text("@@@LINK=loop") },
  { key: "café", data: def("accent é") },
  { key: "日本語", data: def("日本語の定義") },
  { key: "bom", data: text("﻿after bom") },
  { key: "empty", data: text("") },
  { key: "last", data: def("the very last entry") },
];
const styleSheet = "1\n<i>\n</i>\n2\n<u>\n</u>";
const styled = [
  { key: "styled", data: text("`1`one`2`two") },
  { key: "plain", data: text("no tags at all") },
  { key: "lead", data: text("dropped`1`kept") },
  { key: "bad", data: text("`9`unknown") },
];
const mddEntries = [
  { key: "\\style.css", data: text("body{color:red}") },
  { key: "\\img\\logo.png", data: Buffer.from([0x89, 0x50, 0x4e, 0x47, 0, 1, 2, 255]) },
  { key: "\\audio\\a.b.mp3", data: Buffer.from([0xff, 0xfb, 0x90, 0]) },
  { key: "\\space name.png", data: Buffer.from([1, 2, 3]) },
  { key: "\\plain.txt", data: text("plain resource") },
];

const files = {
  "basic.mdx": build(mdxEntries, { keyTypes: [2], recordTypes: [2] }),
  "mixed.mdx": build(mdxEntries, { keyTypes: [0, 1, 2], recordTypes: [1, 0, 2], keyPerBlock: 3, recordsPerBlock: 2 }),
  "encrypted.mdx": build(mdxEntries, { encrypt: 2 }),
  "utf16.mdx": build(mdxEntries, { utf16: true, keyPerBlock: 4 }),
  "v1.mdx": build(mdxEntries, { version: 1.2, keyTypes: [0, 2] }),
  "styled.mdx": build(styled, { styleSheet, keyPerBlock: 1 }),
  "resources.mdd": build(mddEntries, { utf16: true, ext: "mdd", keyTypes: [2, 0], recordTypes: [2, 1] }),
};
for (const [name, data] of Object.entries(files)) fs.writeFileSync(path.join(fixtures, name), data);
fs.writeFileSync(path.join(fixtures, "theme.css"), "body{margin:0}");
// A legacy preset dictionary (src/main/dict.ts): words -> definitions.
{
  const { DatabaseSync } = require("node:sqlite");
  const db = new DatabaseSync(path.join(fixtures, "legacy.sqlite"));
  db.exec("PRAGMA journal_mode = DELETE");
  db.exec("CREATE TABLE definitions (id INTEGER PRIMARY KEY, definition TEXT)");
  db.exec("CREATE TABLE words (word TEXT, definition_id INTEGER)");
  db.exec("INSERT INTO definitions VALUES (1, '<b>hello</b> world')");
  db.exec("INSERT INTO words VALUES ('hello', 1)");
  db.close();
}
fs.writeFileSync(path.join(fixtures, "extra.js"), "console.log(1)");

// ---------- record js-mdict ----------

const attempt = (fn) => {
  try {
    return { ok: fn() };
  } catch (error) {
    return { error: String(error?.message ?? error) };
  }
};

const words = [
  "hello", "Hello", "HELLO", "hello ", " hello", "Hello World", "HelloWorld", "Hello  World", "don't", "dont",
  "a.b", "ab", "dup", "snake_case", "snakecase", "price$", "price", "back\\slash", "backslash", "see-hello",
  "see-hello-crlf", "loop", "café", "cafe", "日本語", "bom", "empty", "last", "missing", "", "(hello)",
];
const lookups = [];
for (const file of ["basic.mdx", "mixed.mdx", "encrypted.mdx", "utf16.mdx", "v1.mdx"]) {
  const dict = new Mdict(path.join(fixtures, file));
  for (const word of words) {
    const result = attempt(() => dict.lookup(word));
    lookups.push({ file, word, ...result });
  }
}
{
  const dict = new Mdict(path.join(fixtures, "styled.mdx"));
  for (const word of ["styled", "plain", "lead", "bad", "nope"]) {
    lookups.push({ file: "styled.mdx", word, ...attempt(() => dict.lookup(word)) });
  }
}
const locates = [];
{
  const dict = new Mdict(path.join(fixtures, "resources.mdd"));
  for (const key of ["\\style.css", "\\STYLE.css", "/style.css", "\\img\\logo.png", "/img/logo.png", "\\audio\\a.b.mp3", "\\space name.png", "\\spacename.png", "\\plain.txt", "\\nope.bin"]) {
    locates.push({ file: "resources.mdd", key, ...attempt(() => dict.locate(key)) });
  }
}

// Transcription of src/main/mdict.ts (MDictHandler.lookup / getResource); that file imports
// electron and cannot run here. `dictsPath` is the folder import copied the files into.
const ADDITION = '<link href="/assets/styles/mdict-theme.css" rel="stylesheet" type="text/css" />';
const handlerLookup = (mdx, word) => {
  const result = new Mdict(mdx).lookup(word)?.definition ?? null;
  if (result?.startsWith("@@@LINK=")) return handlerLookup(mdx, result.substring(8));
  return result ? `${ADDITION}${result}` : null;
};
const handlerResource = (dictsPath, key, mdict) => {
  if (key.match(/\.(css|js)$/)) {
    const file = path.join(dictsPath, mdict.hash, key);
    if (fs.existsSync(file)) return fs.readFileSync(file, { encoding: "base64" });
  }
  try {
    for (const mdd of mdict.mdds) {
      const parsedKey = "\\" + key.replace(/(^[/\\])|([/]$)/, "").replace(/\//g, "\\");
      const data = new Mdict(mdd).locate(parsedKey);
      if (data) return data.definition;
      return "";
    }
  } catch {
    return "";
  }
  return undefined;
};

const dictsPath = fs.mkdtempSync(path.join(fs.realpathSync(process.env.TMPDIR ?? "/tmp"), "mdict-record-"));
const mdxPath = path.join(fixtures, "basic.mdx");
const hash = crypto.createHash("md5").update(fs.readFileSync(mdxPath)).digest("hex");
fs.mkdirSync(path.join(dictsPath, hash));
for (const name of ["theme.css", "extra.js"]) fs.copyFileSync(path.join(fixtures, name), path.join(dictsPath, hash, name));
const mdict = { title: "basic", mdx: mdxPath, mdds: [path.join(fixtures, "resources.mdd")], hash };
const handlerLookups = ["hello", "see-hello", "see-hello-crlf", "loop", "missing", "empty", "bom", "dup"].map((word) => ({
  word,
  ...attempt(() => handlerLookup(mdxPath, word)),
}));
const handlerResources = ["theme.css", "/theme.css", "../theme.css", "extra.js", "missing.css", "style.css", "/style.css", "img/logo.png", "/img/logo.png/", "audio/a.b.mp3", "plain.txt", "nope.bin", "style.css/"].map((key) => ({
  key,
  ...attempt(() => handlerResource(dictsPath, key, mdict) ?? null),
}));
const noMdds = { ...mdict, mdds: [] };
handlerResources.push({ key: "style.css", mdds: "none", ...attempt(() => handlerResource(dictsPath, "style.css", noMdds) ?? null) });
fs.rmSync(dictsPath, { recursive: true, force: true });

fs.writeFileSync(
  path.join(out, "cases.json"),
  JSON.stringify(
    {
      note: "Generated by scripts/mdict-record.mjs from @divisey/js-mdict 5.0.0. ok = result, error = js threw.",
      addition: ADDITION,
      lookups,
      locates,
      handler: { mdxFile: "basic.mdx", mddFile: "resources.mdd", lookups: handlerLookups, resources: handlerResources },
    },
    null,
    1,
  ) + "\n",
);
console.log(`wrote ${Object.keys(files).length} fixtures, ${lookups.length} lookups, ${locates.length} locates`);
