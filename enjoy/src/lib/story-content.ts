import { convert, type FormatCallback } from "html-to-text";

export type StoryBlock =
  | { type: "image"; src: string; alt: string }
  | { type: "paragraph"; text: string };

const LAZY_SRC_ATTRS = [
  "data-src",
  "data-original",
  "data-lazy-src",
  "data-url",
  "data-actualsrc",
] as const;

const IMAGE_TOKEN_RE = /!\[([^\]]*)\]\(([^\s()]+(?:\([^\s()]*\)[^\s()]*)*)\)/g;

const isPlaceholderSrc = (value: string): boolean => {
  const trimmed = value.trim().toLowerCase();
  return (
    !trimmed ||
    trimmed.startsWith("data:") ||
    trimmed.startsWith("blob:") ||
    trimmed.startsWith("javascript:") ||
    trimmed === "about:blank"
  );
};

export function resolveStoryUrl(
  raw: string | null | undefined,
  baseUrl?: string
): string {
  if (!raw) return "";
  const trimmed = raw.trim();
  if (!trimmed || isPlaceholderSrc(trimmed)) return "";
  try {
    const resolved = baseUrl
      ? new URL(trimmed, baseUrl)
      : new URL(trimmed.startsWith("//") ? `https:${trimmed}` : trimmed);
    if (
      resolved.protocol !== "http:" &&
      resolved.protocol !== "https:" &&
      resolved.protocol !== "enjoy:"
    ) {
      return "";
    }
    return resolved.href;
  } catch {
    return "";
  }
}

export function pickSrcsetUrl(srcset: string | null | undefined): string {
  if (!srcset) return "";
  // Split on commas that start a new candidate (followed by whitespace + URL),
  // avoiding commas inside CDN transform paths like `w_800,q_auto/image.png`.
  const candidates = srcset
    .trim()
    .split(/,\s+(?=\S)/)
    .map((entry) => {
      const parts = entry.trim().split(/\s+/);
      const url = parts[0] || "";
      const descriptor = parts[1] || "";
      const match = descriptor.match(/^(\d+(?:\.\d+)?)(w|x)$/i);
      const score = match ? Number(match[1]) * (match[2].toLowerCase() === "w" ? 1 : 1000) : 0;
      return { url, score };
    })
    .filter((candidate) => candidate.url && !isPlaceholderSrc(candidate.url));

  if (candidates.length === 0) return "";
  candidates.sort((a, b) => b.score - a.score);
  return candidates[0].url;
}

const pickImageSource = (img: Element): string => {
  const directSrc = img.getAttribute("src") || "";
  if (!isPlaceholderSrc(directSrc)) return directSrc;

  for (const attr of LAZY_SRC_ATTRS) {
    const value = img.getAttribute(attr) || "";
    if (!isPlaceholderSrc(value)) return value;
  }

  const fromImgSrcset =
    pickSrcsetUrl(img.getAttribute("srcset")) ||
    pickSrcsetUrl(img.getAttribute("data-srcset"));
  if (fromImgSrcset) return fromImgSrcset;

  const parent = img.parentElement;
  if (parent && parent.tagName.toLowerCase() === "picture") {
    for (const source of Array.from(parent.querySelectorAll("source"))) {
      const fromSource =
        pickSrcsetUrl(source.getAttribute("srcset")) ||
        pickSrcsetUrl(source.getAttribute("data-srcset"));
      if (fromSource) return fromSource;
    }
  }

  return "";
};

/**
 * Resolves lazy-loaded, `<picture>`/`srcset`, and relative image URLs in-place
 * and simplifies CMS wrapper divs / duplicate desktop-mobile figures so
 * Readability preserves article images in their original document order.
 */
export function normalizeDocumentImages(doc: Document, baseUrl?: string): void {
  // 1. Drop <noscript> image fallbacks when the same container already has an <img>.
  for (const ns of Array.from(doc.querySelectorAll("noscript"))) {
    if (ns.parentElement?.querySelector(":scope > img")) {
      ns.remove();
    }
  }

  // 2. Resolve every <img> to an absolute src and clear lazy attrs so
  //    Readability's own lazy-image pass does not overwrite src with a relative path.
  for (const img of Array.from(doc.querySelectorAll("img"))) {
    const candidate = pickImageSource(img);
    const resolved = resolveStoryUrl(candidate, baseUrl);
    if (resolved) {
      img.setAttribute("src", resolved);
      img.removeAttribute("srcset");
      for (const attr of LAZY_SRC_ATTRS) {
        img.removeAttribute(attr);
      }
      img.removeAttribute("data-srcset");
    }
  }

  // 3. Deduplicate responsive desktop/mobile <figure> pairs that point to the same
  //    image, and strip inner wrapper divs around the image inside each <figure>.
  const seenByParent = new Map<Element | null, Set<string>>();
  for (const figure of Array.from(doc.querySelectorAll("figure"))) {
    const img = figure.querySelector("img[src]");
    const src = img?.getAttribute("src") || "";
    if (!img || !src) continue;
    const parent = figure.parentElement;
    let seen = seenByParent.get(parent);
    if (!seen) {
      seen = new Set<string>();
      seenByParent.set(parent, seen);
    }
    if (seen.has(src)) {
      figure.remove();
      continue;
    }
    seen.add(src);
    const caption = figure.querySelector("figcaption");
    figure.textContent = "";
    figure.appendChild(img);
    if (caption) figure.appendChild(caption);
  }

  // 4. Unwrap redundant single-child wrapper <div>s (common in block-based CMS grids)
  //    so Readability scores the shared article container instead of isolated blocks.
  let changed = true;
  while (changed) {
    changed = false;
    for (const div of Array.from(doc.querySelectorAll("div"))) {
      if (!div.parentElement || div.parentElement.tagName.toLowerCase() === "body") {
        continue;
      }
      const hasDirectText = Array.from(div.childNodes).some(
        (node) => node.nodeType === 3 && (node.textContent || "").trim().length > 0
      );
      if (hasDirectText) continue;
      if (div.children.length === 1) {
        const only = div.children[0];
        const tag = only.tagName.toLowerCase();
        if (tag === "div" || tag === "figure") {
          div.replaceWith(only);
          changed = true;
        }
      }
    }
  }

  // 5. Attach standalone <figure> siblings into an adjacent prose <div> so
  //    Readability's sibling-scoring loop keeps them in document order.
  for (const figure of Array.from(doc.querySelectorAll("figure"))) {
    if (!figure.querySelector("img[src]")) continue;
    const prev = figure.previousElementSibling;
    const next = figure.nextElementSibling;
    if (prev && prev.tagName.toLowerCase() === "div" && prev.querySelector("p")) {
      prev.appendChild(figure);
    } else if (next && next.tagName.toLowerCase() === "div" && next.querySelector("p")) {
      next.prepend(figure);
    }
  }
}

const sanitizeAlt = (alt: string | undefined): string =>
  (alt || "")
    .replace(/[\r\n]+/g, " ")
    .replace(/[[\]]/g, "")
    .replace(/\s+/g, " ")
    .trim();

export function extractStoryContent(
  articleHtml: string,
  baseUrl?: string
): string {
  const storyImage: FormatCallback = (elem, _walk, builder) => {
    const src = resolveStoryUrl(elem.attribs?.src, baseUrl);
    if (!src) return;
    const alt = sanitizeAlt(elem.attribs?.alt);
    builder.openBlock({ leadingLineBreaks: 2 });
    builder.addInline(`![${alt}](${src})`);
    builder.closeBlock({ trailingLineBreaks: 2 });
  };

  return convert(articleHtml, {
    wordwrap: false,
    formatters: {
      storyImage,
    },
    selectors: [
      {
        selector: "a",
        options: {
          hideLinkHrefIfSameAsText: true,
          ignoreHref: true,
        },
      },
      {
        selector: "img",
        format: "storyImage",
      },
    ],
  });
}

export function parseStoryBlocks(content: string): StoryBlock[] {
  if (!content) return [];
  const blocks: StoryBlock[] = [];
  const rawParagraphs = content.split(/\r?\n\s*\r?\n/);

  for (const raw of rawParagraphs) {
    const chunk = raw.trim();
    if (!chunk) continue;

    IMAGE_TOKEN_RE.lastIndex = 0;
    let cursor = 0;
    let match: RegExpExecArray | null;
    while ((match = IMAGE_TOKEN_RE.exec(chunk)) !== null) {
      const before = chunk.slice(cursor, match.index).trim();
      if (before) blocks.push({ type: "paragraph", text: before });
      blocks.push({
        type: "image",
        alt: match[1].trim(),
        src: match[2].trim(),
      });
      cursor = match.index + match[0].length;
    }
    const after = chunk.slice(cursor).trim();
    if (after) blocks.push({ type: "paragraph", text: after });
  }

  return blocks;
}

export function stripStoryImages(content: string): string {
  return parseStoryBlocks(content)
    .filter((block): block is { type: "paragraph"; text: string } => block.type === "paragraph")
    .map((block) => block.text)
    .join("\n\n");
}
