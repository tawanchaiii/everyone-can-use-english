// Records what the Electron providers (src/main/providers/*) answer for saved pages, so
// the Rust parsers (src-tauri/src/providers) are compared against them (ADR-011).
//
//   node scripts/providers-record.mjs      (from enjoy/, with node_modules installed)
//
// The real provider classes run, bundled with esbuild; only `electron` and the logger are
// stubbed. The stub WebContentsView serves the fixture page and records the URL asked for.
import fs from "node:fs";
import path from "node:path";
import { pathToFileURL } from "node:url";
import { build } from "esbuild";

const root = path.resolve(import.meta.dirname, "..");
const out = path.join(root, "rust", "app-cases", "providers");
// Inside the project so the bundle resolves `cheerio` from node_modules.
const temp = fs.mkdtempSync(path.join(root, ".providers-record-"));

const stubs = {
  electron: `
    import { EventEmitter } from "node:events";
    class Contents extends EventEmitter {
      destroyed = false;
      loadURL(url) {
        globalThis.__RECORD__.urls.push(url);
        setTimeout(() => { this.emit("did-stop-loading"); this.emit("did-finish-load"); }, 0);
        return new Promise((resolve) => setTimeout(resolve, 1));
      }
      executeJavaScript(code) {
        const page = globalThis.__PAGE__;
        return Promise.resolve(code.includes(".icon-send") ? page.afterClick ?? page.html : page.html);
      }
      isDestroyed() { return this.destroyed; }
      close() { this.destroyed = true; }
    }
    export class WebContentsView { webContents = new Contents(); }
    export const ipcMain = { handle() {} };
  `,
  logger: `const noop = () => {}; export default { scope: () => ({ debug: noop, warn: noop, error: noop, info: noop }) };`,
};

const bundle = path.join(temp, "providers.mjs");
await build({
  stdin: {
    contents: `export * from "./src/main/providers/index.ts";`,
    resolveDir: root,
    loader: "ts",
  },
  bundle: true,
  platform: "node",
  format: "esm",
  outfile: bundle,
  packages: "external",
  logLevel: "silent",
  plugins: [
    {
      name: "stubs",
      setup(api) {
        api.onResolve({ filter: /^electron$/ }, () => ({ path: "electron", namespace: "stub" }));
        api.onResolve({ filter: /^@main\/logger$/ }, () => ({ path: "logger", namespace: "stub" }));
        api.onLoad({ filter: /^electron$/, namespace: "stub" }, () => ({ loader: "js", contents: stubs.electron }));
        api.onLoad({ filter: /^logger$/, namespace: "stub" }, () => ({ loader: "js", contents: stubs.logger }));
      },
    },
  ],
});
const { AudibleProvider, TedProvider, YoutubeProvider } = await import(pathToFileURL(bundle).href);

// ---------- fixtures ----------

const audibleBook = (n, extra = {}) => `
<li class="bc-list-item productListItem">
  <img src="https://m.media-amazon.com/cover${n}.jpg">
  <h3 class="bc-heading"><a class="bc-link" href="${extra.href ?? `/pd/Book-${n}/B00${n}?ref=x&qid=1`}">  Book ${n}  </a></h3>
  <ul>
  ${extra.noSubtitle ? "" : `<li class="subtitle"> Subtitle ${n} </li>`}
  <li class="authorLabel">By: <a class="bc-link" href="/author/a${n}">Author ${n}</a></li>
  <li class="narratorLabel">Narrated by: <a class="bc-link" href="/n">Narrator ${n}</a>, <a class="bc-link" href="/n2">Second ${n}</a></li>
  <li class="languageLabel">Language: English</li>
  </ul>
  ${extra.noSample ? "" : `<button data-mp3="https://samples.example.test/${n}.mp3">Play</button>`}
</li>`;
const audiblePage = (books, { last = false, categories = true } = {}) => `<html><body>
<div class="leftSlot">${
  categories
    ? `<a class="refinementFormLink" href="/adblbestsellers?searchCategory=18574426011&node=1">  Arts &amp; Entertainment </a>
  <a class="refinementFormLink" href="/adblbestsellers?node=2&searchCategory=18574597011">Biographies</a>
  <a class="refinementFormLink" href="/adblbestsellers?searchCategory=abc">Not a number</a>
  <a class="refinementFormLink" href="/adblbestsellers?searchCategory=12abc">Twelve</a>
  <a class="refinementFormLink" href="/adblbestsellers">No id</a>
  <a class="refinementFormLink" href="/x?searchCategory=5">   </a>
  <a class="refinementFormLink" href="searchCategory=77">Bare query</a>
  <a class="refinementFormLink" href="/x?searchCategory=3%2B4+5">Encoded</a>`
    : ""
}</div>
<ul>${books.join("\n")}</ul>
<span class="nextButton"><a ${last ? 'aria-disabled="true"' : ""}>Next</a></span>
</body></html>`;

const tedPage = (data) =>
  `<html><head><script id="__NEXT_DATA__" type="application/json">${data}</script></head><body></body></html>`;
const ideaPost = (n, { url = `https://ideas.ted.com/post-${n}/`, img = true, p = 2 } = {}) => `
<article class="post block">
  ${url ? `<a class="block-post-link" href="${url}">link</a>` : ""}
  ${img ? `<img src="https://ideas.ted.com/img${n}.jpg">` : ""}
  <h2 class="block-entry-title">Idea ${n}</h2>
  ${Array.from({ length: p }, (_, i) => `<p>Text ${n}.${i}</p>`).join("")}
</article>`;

const ytWrap = (...scripts) => `<html><body>${scripts.map((s) => `<script>${s}</script>`).join("")}</body></html>`;
const ytVideo = (id, title, extra = {}) => ({
  richItemRenderer: {
    content: {
      videoRenderer: {
        videoId: id,
        title: extra.title ?? { runs: [{ text: title.slice(0, 3) }, { text: title.slice(3) }] },
        thumbnail: { thumbnails: extra.thumbnails ?? [{ url: `https://i.ytimg.com/${id}/small.jpg` }, { url: `https://i.ytimg.com/${id}/big.jpg` }] },
        ...(extra.duration ? { lengthText: { simpleText: extra.duration } } : {}),
      },
    },
  },
});
const ytLockup = (id, title, thumb, duration) => ({
  richItemRenderer: {
    content: {
      lockupViewModel: {
        contentType: "LOCKUP_CONTENT_TYPE_VIDEO",
        contentId: id,
        metadata: { lockupMetadataViewModel: { title: { content: title } } },
        contentImage: {
          thumbnailViewModel: {
            image: { sources: [{ url: thumb }] },
            overlays: [
              { other: 1 },
              { thumbnailBottomOverlayViewModel: { badges: [{ nope: 1 }, { thumbnailBadgeViewModel: { text: duration } }] } },
            ],
          },
        },
      },
    },
  },
});
const ytData = (contents, name = "Channel é") => ({
  metadata: { channelMetadataRenderer: { title: name } },
  contents: {
    twoColumnBrowseResultsRenderer: {
      tabs: [{ tabRenderer: {} }, { tabRenderer: { content: { sectionListRenderer: {} } } }, { tabRenderer: { content: { richGridRenderer: { contents } } } }],
    },
  },
});
const ytItems = [
  ytVideo("vid-one", "First video", { duration: "1:23" }),
  { richItemRenderer: { content: { adSlotRenderer: {} } } },
  { continuationItemRenderer: {} },
  ytVideo("vid-two", "Second video"),
  ytLockup("vid-three", "Lockup video", "https://i.ytimg.com/vid-three.jpg", "8:19"),
  { richItemRenderer: { content: { lockupViewModel: { contentType: "LOCKUP_CONTENT_TYPE_PLAYLIST", contentId: "pl" } } } },
  ytVideo("", "no id"),
  ytVideo("no-title", "", { title: { simpleText: "   " } }),
  ytVideo("no-thumb", "No thumb", { thumbnails: [{ url: " " }] }),
  ytVideo("simple-title", "x", { title: { simpleText: "  Simple  " }, duration: "0:09" }),
  ytVideo("string-title", "x", { title: "Plain string" }),
];

const fixtures = {
  "audible-list": audiblePage([audibleBook(1), audibleBook(2, { noSubtitle: true, noSample: true }), audibleBook(3, { href: "https://www.audible.com/pd/Abs/B003?x=1" })]),
  "audible-last": audiblePage([audibleBook(4)], { last: true, categories: false }),
  "audible-bad-href": audiblePage([audibleBook(5, { href: "http://" })]),
  "audible-empty": "",
  "ted-talks": tedPage(JSON.stringify({ props: { pageProps: { talks: [{ id: 1, title: "A ü talk", slug: "a" }, { id: 2 }] } } })),
  "ted-bad-json": tedPage("{not json"),
  "ted-no-page-props": tedPage(JSON.stringify({ props: {} })),
  "ted-no-talks": tedPage(JSON.stringify({ props: { pageProps: {} } })),
  "ted-primitive-page-props": tedPage(JSON.stringify({ props: { pageProps: "x" } })),
  "ted-null-data": tedPage("null"),
  "ted-ideas": `<html><body>${[ideaPost(1), ideaPost(2, { img: false, p: 0 }), ideaPost(3, { url: "" })].join("")}<div class="post">not a block</div></body></html>`,
  "ted-talk-page": `<html><body><button class="x"><i class="icon-send"></i></button></body></html>`,
  "ted-talk-downloads": `<html><body><a href="https://download.ted.com/a.mp3"><i class="icon-headphones"></i></a><div><a href="https://download.ted.com/v.mp4"><span class="icon-video"></span></a></div></body></html>`,
  "ted-talk-none": `<html><body><i class="icon-headphones"></i><span class="icon-video"></span></body></html>`,
  "youtube-channel": ytWrap(`var a = 1;`, `window.x = "{";var ytInitialData = ${JSON.stringify(ytData(ytItems))};`),
  "youtube-braces-in-strings": ytWrap(`const ytInitialData = ${JSON.stringify(ytData([ytVideo("brace-id", "Say } and { \" \\", { duration: "2:00" })]))}; var after = {};`),
  "youtube-second-assignment": ytWrap(`ytInitialData = {broken: ; ytInitialData = ${JSON.stringify(ytData([ytVideo("second-ok", "Second ok")], "  Spaced  "))};`),
  "youtube-invalid": ytWrap(`var ytInitialData = {invalid json};`),
  "youtube-none": `<html><body>No data</body></html>`,
  "youtube-no-contents": ytWrap(`var ytInitialData = {"contents":{}};`),
  "youtube-empty-name": ytWrap(`var ytInitialData = ${JSON.stringify({ ...ytData([ytVideo("n1", "Nameless")], "  ") })};`),
};

fs.rmSync(out, { recursive: true, force: true });
fs.mkdirSync(path.join(out, "fixtures"), { recursive: true });
for (const [name, html] of Object.entries(fixtures)) {
  fs.writeFileSync(path.join(out, "fixtures", `${name}.html`), html);
}

// ---------- cases ----------

const cases = [];
const run = async (name, provider, method, args, page, afterClick) => {
  globalThis.__RECORD__ = { urls: [] };
  globalThis.__PAGE__ = { html: fixtures[page], afterClick: afterClick && fixtures[afterClick] };
  let result;
  let error;
  try {
    const raw = await provider[method](...args);
    result = raw === undefined ? null : JSON.parse(JSON.stringify(raw));
  } catch (e) {
    error = String(e?.message ?? e);
  }
  cases.push({ name, method, args, page, afterClick: afterClick ?? null, urls: globalThis.__RECORD__.urls, ...(error ? { error } : { result }) });
};

const audible = new AudibleProvider();
await run("audible categories", audible, "categories", [], "audible-list");
await run("audible bestsellers default", audible, "bestsellers", [], "audible-list");
await run("audible bestsellers params", audible, "bestsellers", [{ page: 3, category: 18574426011, pageSize: 10 }], "audible-list");
await run("audible last page", audible, "bestsellers", [{ page: 2 }], "audible-last");
await run("audible empty page", audible, "bestsellers", [], "audible-empty");
await run("audible categories empty page", audible, "categories", [], "audible-empty");
await run("audible bad href", audible, "bestsellers", [], "audible-bad-href");

const ted = new TedProvider();
for (const page of ["ted-talks", "ted-bad-json", "ted-no-page-props", "ted-no-talks", "ted-primitive-page-props", "ted-null-data"]) {
  await run(`ted talks ${page}`, ted, "talks", [], page);
}
await run("ted talks empty page", ted, "talks", [], "audible-empty");
await run("ted ideas", ted, "ideas", [], "ted-ideas");
await run("ted download talk", ted, "downloadTalk", ["https://www.ted.com/talks/some_talk"], "ted-talk-page", "ted-talk-downloads");
await run("ted download talk no links", ted, "downloadTalk", ["https://ted.com/talks/x"], "ted-talk-page", "ted-talk-none");
await run("ted download talk bad url", ted, "downloadTalk", ["https://example.com/talks/x"], "ted-talk-page");
await run("ted download talk unanchored url", ted, "downloadTalk", ["see https://ted.com/talks/x ok"], "ted-talk-page", "ted-talk-downloads");

const youtube = new YoutubeProvider(2000);
for (const page of ["youtube-channel", "youtube-braces-in-strings", "youtube-second-assignment", "youtube-invalid", "youtube-none", "youtube-no-contents", "youtube-empty-name"]) {
  await run(`youtube ${page}`, youtube, "videos", ["@some_channel"], page);
}

fs.writeFileSync(path.join(out, "cases.json"), `${JSON.stringify(cases, null, 2)}\n`);
fs.rmSync(temp, { recursive: true, force: true });
console.log(`wrote ${cases.length} cases and ${Object.keys(fixtures).length} fixtures to ${out}`);
