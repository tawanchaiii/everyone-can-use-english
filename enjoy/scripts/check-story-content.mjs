import assert from "node:assert/strict";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { build } from "esbuild";
import { JSDOM } from "jsdom";
import { Readability } from "@mozilla/readability";

const root = resolve(import.meta.dirname, "..");
const tempDir = mkdtempSync(join(tmpdir(), "enjoy-story-content-"));

try {
  const outFile = join(tempDir, "story-content.mjs");
  await build({
    entryPoints: [join(root, "src/lib/story-content.ts")],
    bundle: true,
    format: "esm",
    platform: "node",
    outfile: outFile,
  });

  const {
    resolveStoryUrl,
    pickSrcsetUrl,
    normalizeDocumentImages,
    extractStoryContent,
    parseStoryBlocks,
    stripStoryImages,
  } = await import(`${pathToFileURL(outFile).href}?t=${Date.now()}`);

  const baseUrl =
    "https://www.thoughtworks.com/insights/blog/agile-engineering-practices/refactoring-the-engine";

  // 1. URL resolution
  assert.equal(
    resolveStoryUrl("/content/dam/tw/diagram.png", baseUrl),
    "https://www.thoughtworks.com/content/dam/tw/diagram.png"
  );
  assert.equal(
    resolveStoryUrl("//cdn.thoughtworks.com/a.webp", baseUrl),
    "https://cdn.thoughtworks.com/a.webp"
  );
  assert.equal(resolveStoryUrl("data:image/gif;base64,R0lGODlhAQAB", baseUrl), "");
  assert.equal(resolveStoryUrl("javascript:alert(1)", baseUrl), "");

  // 2. srcset selection (including commas inside CDN transform paths)
  assert.equal(
    pickSrcsetUrl(
      "https://cdn.example.com/w_400,q_auto/fig.png 400w, https://cdn.example.com/w_1200,q_auto/fig.png 1200w"
    ),
    "https://cdn.example.com/w_1200,q_auto/fig.png"
  );

  // 3. Full Readability + html-to-text pipeline with relative, lazy, and <picture> images
  const dom = new JSDOM(
    `<!doctype html><html><head><title>Refactoring the Engine</title></head><body>
      <article>
        <h1>Refactoring the Engine</h1>
        <p>Teams face intense pressure to deliver features every day. Freezing work for six months to reinvent the delivery engine from scratch is not an option.</p>
        <picture>
          <source srcset="/content/dam/tw/small.png 600w, /content/dam/tw/large.png 1400w" />
          <img src="" alt="Value stream mapping" />
        </picture>
        <p>Yet you also cannot fix delivery bottlenecks simply by pouring AI on top of them. Identify tiny, low-risk interventions and iterate.</p>
        <img src="data:image/svg+xml;base64,PHN2Zz48L3N2Zz4=" data-src="/content/dam/tw/loop.png?v=1.2" alt="Iterative loop" />
        <p>Vote on pain points with the team to pick a single bottleneck and look upstream as well.</p>
      </article>
    </body></html>`
  );

  normalizeDocumentImages(dom.window.document, baseUrl);
  const article = new Readability(dom.window.document).parse();
  assert.ok(article, "Readability should parse the article");

  const content = extractStoryContent(article.content, baseUrl);
  const blocks = parseStoryBlocks(content);
  const images = blocks.filter((block) => block.type === "image");

  assert.deepEqual(images, [
    {
      type: "image",
      alt: "Value stream mapping",
      src: "https://www.thoughtworks.com/content/dam/tw/large.png",
    },
    {
      type: "image",
      alt: "Iterative loop",
      src: "https://www.thoughtworks.com/content/dam/tw/loop.png?v=1.2",
    },
  ]);

  // 4. Legacy inline ![](url) and URLs with parentheses
  const legacyBlocks = parseStoryBlocks(
    "First paragraph.\n\n![](https://upload.wikimedia.org/File_(1).png)\n\nSecond paragraph."
  );
  assert.deepEqual(legacyBlocks, [
    { type: "paragraph", text: "First paragraph." },
    {
      type: "image",
      alt: "",
      src: "https://upload.wikimedia.org/File_(1).png",
    },
    { type: "paragraph", text: "Second paragraph." },
  ]);

  // 5. Block-based CMS layout (nested wrapper divs + duplicate desktop/mobile figures + noscript)
  const cmsDom = new JSDOM(
    `<!doctype html><html><head><title>Refactoring the Engine</title></head><body>
      <main><div class="grid">
        <div class="text-block"><div class="inner"><div class="prose">
          <p>Most discussions about AI in software development ignore a basic reality: teams start from fundamentally different engineering baselines, and AI amplifies whatever maturity is already present.</p>
          <p>Comprehensive automated tests, trunk-based integration and fast deployment guardrails absorb AI-generated micro-changes effortlessly.</p>
        </div></div></div>
        <div class="image-block"><div class="inner">
          <figure class="desktop"><div class="play-pause-show-hide">
            <noscript><img src="/content/dam/tw/spectrum.png" alt="Spectrum"></noscript>
            <img data-src="/content/dam/tw/spectrum.png" alt="Spectrum" class="lazyload">
          </div></figure>
          <figure class="mobile"><div class="play-pause-show-hide">
            <noscript><img src="/content/dam/tw/spectrum.png" alt="Spectrum"></noscript>
            <img data-src="/content/dam/tw/spectrum.png" alt="Spectrum" class="lazyload">
          </div></figure>
        </div></div>
        <div class="text-block"><div class="inner"><div class="prose">
          <p>At the low-maturity end, generating code faster without automated safety nets chokes downstream bottlenecks and review queues collapse under unverified inventory.</p>
          <p>Treat each sprint as a bounded workflow experiment targeting one pacing constraint from your path-to-production map.</p>
        </div></div></div>
      </div></main>
    </body></html>`
  );
  normalizeDocumentImages(cmsDom.window.document, baseUrl);
  const cmsArticle = new Readability(cmsDom.window.document).parse();
  assert.ok(cmsArticle, "Readability should parse the CMS grid article");
  const cmsBlocks = parseStoryBlocks(extractStoryContent(cmsArticle.content, baseUrl));
  assert.deepEqual(
    cmsBlocks.filter((block) => block.type === "image"),
    [
      {
        type: "image",
        alt: "Spectrum",
        src: "https://www.thoughtworks.com/content/dam/tw/spectrum.png",
      },
    ]
  );

  // 6. stripStoryImages removes all image tokens for NLP
  const textOnly = stripStoryImages(content);
  assert.ok(!textOnly.includes("https://www.thoughtworks.com/content/dam"));
  assert.ok(textOnly.includes("Teams face intense pressure"));
  assert.ok(textOnly.includes("Vote on pain points"));

  console.log("PASS: story image normalization, Readability extraction, and block parsing.");
} finally {
  rmSync(tempDir, { recursive: true, force: true });
}
