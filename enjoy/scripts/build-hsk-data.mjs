// Builds the offline HSK 3.0 data from two pinned upstream sources.
//   node scripts/build-hsk-data.mjs          download, verify, write outputs, self-check
//   node scripts/build-hsk-data.mjs --check  re-download and verify the committed outputs only
//
// Outputs (committed):
//   src/constants/hsk.json                 [{ word, pinyin, level, frequency, meaning }]
//   src/constants/hsk-chars.json           { char: HSK 2.0 level } for HSK 3.0 characters in HSK 2.0
//   assets/hanzi/<codepoint hex>.json      hanzi-writer-data stroke files, byte-identical
//   assets/hanzi/ARPHICPL.TXT              Arphic Public License, byte-identical
//   assets/licenses/complete-hsk-vocabulary.txt   MIT text at the pinned commit
import { createHash } from "node:crypto";
import { spawnSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { pinyin } from "pinyin-pro";

const VOCAB_SHA = "7ac65bf1a6387d35f1ade478906172a19311c7f9";
const VOCAB_BASE = `https://raw.githubusercontent.com/drkameleon/complete-hsk-vocabulary/${VOCAB_SHA}`;
const COMPLETE_SHA256 = "c869a0ce353279c9333d9b42c31fc3549785e8b40673dab57ee42bc99cd14131";
const WRITER_TARBALL = "https://registry.npmjs.org/hanzi-writer-data/-/hanzi-writer-data-2.0.1.tgz";
const WRITER_INTEGRITY =
  "sha512-nbQwM+MaryGoq7pBMIZLCd3lFq03nXuJuwku1+6UbjL58uU+9OULVcMkoNvNuJSoIV7f1bbPRfD4D/LQa5S7qg==";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const out = {
  hsk: path.join(root, "src/constants/hsk.json"),
  hsk2: path.join(root, "src/constants/hsk-chars.json"),
  hanzi: path.join(root, "assets/hanzi"),
  licenses: path.join(root, "assets/licenses"),
};
const checkOnly = process.argv.includes("--check");

const fetchBuf = async (url) => {
  const res = await fetch(url);
  if (!res.ok) throw new Error(`${url}: ${res.status}`);
  return Buffer.from(await res.arrayBuffer());
};
const fail = (msg) => {
  console.error(`FAIL: ${msg}`);
  process.exit(1);
};
const hex = (ch) => ch.codePointAt(0).toString(16);
const isHan = (ch) => /\p{Script=Han}/u.test(ch);

const complete = await fetchBuf(`${VOCAB_BASE}/complete.json`);
if (createHash("sha256").update(complete).digest("hex") !== COMPLETE_SHA256)
  fail("complete.json sha256 mismatch");
const tgz = await fetchBuf(WRITER_TARBALL);
if (`sha512-${createHash("sha512").update(tgz).digest("base64")}` !== WRITER_INTEGRITY)
  fail("hanzi-writer-data integrity mismatch");

const tmp = fs.mkdtempSync(path.join(os.tmpdir(), "hsk-"));
fs.writeFileSync(path.join(tmp, "h.tgz"), tgz);
if (spawnSync("tar", ["xzf", "h.tgz"], { cwd: tmp }).status !== 0) fail("tar failed");
const pkg = path.join(tmp, "package");

// complete.json lists readings in dictionary order, not by use: 都 gives the surname "Dū"
// before "dōu: all", 个 "gě: used in 自个儿" before "gè", 打 "dá: dozen" before "dǎ".
// Keep the common readings (lowercase pinyin, not a variant, "used in" or "see" pointer)
// and take the one pinyin-pro reads for the word, as the transcripts do. Proper nouns such
// as 中国 have no common reading and keep their first one.
const pointer = /^((old |unofficial )?variant of|used in |see )/i;
const flat = (text) => text.normalize("NFC").replace(/\s+/g, "");
// pinyin-pro reads a lone 了 as liǎo; the HSK 1 word is the particle le.
const READING = { 了: "le" };
const commonForm = (word, forms) => {
  const common = forms.filter(
    (f) => /^\p{Ll}/u.test(f.transcriptions.pinyin) && !pointer.test(f.meanings[0] ?? "")
  );
  const read = READING[word] ?? flat(pinyin(word, { toneType: "symbol", type: "array" }).join(""));
  return common.find((f) => flat(f.transcriptions.pinyin) === read) ?? common[0] ?? forms[0];
};

// Glosses in dictionary order up to about 50 characters, so 等 reads "class; rank; grade;
// equal to; same as; to wait for" rather than only "class".
const MEANING_CHARS = 50;
const meaningOf = (all) => {
  const glosses = all.filter((gloss) => !pointer.test(gloss));
  let out = glosses[0] ?? all[0] ?? "";
  for (const gloss of glosses.slice(1)) {
    if (out.length + 2 + gloss.length > MEANING_CHARS) break;
    out += `; ${gloss}`;
  }
  return out;
};

const words = [];
for (const e of JSON.parse(complete)) {
  const levels = e.level.filter((l) => /^new-[1-7]$/.test(l)).map((l) => Number(l.slice(4)));
  if (!levels.length) continue;
  const form = commonForm(e.simplified, e.forms);
  words.push({
    word: e.simplified,
    pinyin: form.transcriptions.pinyin,
    level: Math.min(...levels),
    frequency: e.frequency,
    meaning: meaningOf(form.meanings),
  });
}
words.sort((a, b) => a.level - b.level || a.frequency - b.frequency);
const chars = [...new Set(words.flatMap((w) => [...w.word]).filter(isHan))];

// HSK 2.0 level of each character: the lowest "old-N" of any word containing it, over the
// whole list (HSK 2.0 words missing from HSK 3.0 count too, e.g. 第).
const hsk2 = {};
for (const e of JSON.parse(complete)) {
  const old = e.level.filter((l) => /^old-[1-6]$/.test(l)).map((l) => Number(l.slice(4)));
  if (!old.length) continue;
  for (const ch of e.simplified) if (isHan(ch)) hsk2[ch] = Math.min(hsk2[ch] ?? 9, ...old);
}
const charsHsk2 = Object.fromEntries(chars.filter((c) => c in hsk2).map((c) => [c, hsk2[c]]));

const selfCheck = () => {
  let bytes = 0;
  for (const ch of chars) {
    const dst = path.join(out.hanzi, `${hex(ch)}.json`);
    if (!fs.existsSync(dst)) fail(`missing stroke file for ${ch}`);
    const a = fs.readFileSync(dst);
    if (!a.equals(fs.readFileSync(path.join(pkg, `${ch}.json`)))) fail(`${ch} differs from the tarball`);
    bytes += a.length;
  }
  if (!fs.readFileSync(path.join(out.hanzi, "ARPHICPL.TXT")).equals(fs.readFileSync(path.join(pkg, "ARPHICPL.TXT"))))
    fail("ARPHICPL.TXT differs from the tarball");
  const extra = fs.readdirSync(out.hanzi).filter((f) => /^[0-9a-f]+\.json$/.test(f)).length;
  if (extra !== chars.length) fail(`${extra} stroke files on disk, ${chars.length} characters needed`);
  if (fs.readFileSync(out.hsk, "utf8") !== JSON.stringify(words)) fail("hsk.json differs from a fresh build");
  if (fs.readFileSync(out.hsk2, "utf8") !== JSON.stringify(charsHsk2)) fail("hsk-chars.json differs from a fresh build");
  console.log(`self-check ok: ${words.length} words, ${chars.length} characters (${Object.keys(charsHsk2).length} in HSK 2.0), ${bytes} bytes`);
};

if (!checkOnly) {
  fs.rmSync(out.hanzi, { recursive: true, force: true });
  fs.mkdirSync(out.hanzi, { recursive: true });
  fs.mkdirSync(out.licenses, { recursive: true });
  for (const ch of chars) {
    const src = path.join(pkg, `${ch}.json`);
    if (!fs.existsSync(src)) fail(`hanzi-writer-data has no file for ${ch}`);
    fs.copyFileSync(src, path.join(out.hanzi, `${hex(ch)}.json`));
  }
  fs.copyFileSync(path.join(pkg, "ARPHICPL.TXT"), path.join(out.hanzi, "ARPHICPL.TXT"));
  fs.writeFileSync(path.join(out.licenses, "complete-hsk-vocabulary.txt"), await fetchBuf(`${VOCAB_BASE}/LICENSE`));
  fs.writeFileSync(out.hsk, JSON.stringify(words));
  fs.writeFileSync(out.hsk2, JSON.stringify(charsHsk2));
}
selfCheck();
fs.rmSync(tmp, { recursive: true, force: true });
